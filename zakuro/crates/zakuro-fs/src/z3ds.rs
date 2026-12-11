//! Z3DS (`.zcci`, `.zcxi`, `.zcia`, `.z3dsx`) seekable Zstandard container reader,
//! compatible with Azahar's compressed 3DS ROM format.
//!
//! Layout (`Z3DSFileHeader`, little-endian, 0x20 bytes):
//! - `0x00..0x04`: `magic` (`b"Z3DS"`)
//! - `0x04..0x08`: `underlying_magic` (`b"NCSD"`, `b"NCCH"`, `b"CIA\0"`, `b"3DSX"`)
//! - `0x08`: `version` (`1`)
//! - `0x09`: `reserved`
//! - `0x0A..0x0C`: `header_size` (`>= 0x20`)
//! - `0x0C..0x10`: `metadata_size`
//! - `0x10..0x18`: `compressed_size`
//! - `0x18..0x20`: `uncompressed_size`
//!
//! Followed by optional metadata (`metadata_size` bytes), then a standard
//! Seekable Zstandard stream (`compressed_size` bytes) ending with a Zstd
//! skippable seek-table frame (`0x184D_2A5E` header + entries + 9-byte footer
//! ending in `0x8F92_EAB1`). Each frame decompresses independently and is cached
//! on demand via an LRU frame cache so ROM reads need no full decompression.

use std::collections::VecDeque;
use std::fs::File;
use std::sync::Mutex;

#[cfg(target_os = "horizon")]
use std::io::{Read, Seek, SeekFrom};

#[cfg(not(target_os = "horizon"))]
use memmap2::Mmap;
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};

use crate::FsError;

pub const Z3DS_MAGIC: &[u8; 4] = b"Z3DS";
const Z3DS_HEADER_SIZE: usize = 0x20;
const Z3DS_VERSION: u8 = 1;

const SEEK_TABLE_SKIPPABLE_MAGIC: u32 = 0x184D_2A5E;
const SEEK_TABLE_FOOTER_MAGIC: u32 = 0x8F92_EAB1;
const SEEK_FOOTER_LEN: u64 = 9;
const SKIPPABLE_HEADER_LEN: u64 = 8;

/// Maximum per-frame uncompressed size we accept from an untrusted seek table (256 MiB).
const MAX_FRAME_DECOMPRESSED_BYTES: u32 = 256 * 1024 * 1024;
/// Total LRU cache budget for decompressed Z3DS frames (64 MiB: holds ~256
/// standard 256 KiB `.zcci`/`.zcxi` frames or two 32 MiB `.zcia` frames).
const MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub struct Z3dsHeader {
    pub underlying_magic: [u8; 4],
    pub version: u8,
    pub header_size: u16,
    pub metadata_size: u32,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
}

#[derive(Debug, Clone, Copy)]
struct FrameEntry {
    compressed_offset: u64,
    compressed_size: u32,
    decompressed_offset: u64,
    decompressed_size: u32,
}

enum Backing {
    #[cfg(not(target_os = "horizon"))]
    Mmap(Mmap),
    #[cfg(target_os = "horizon")]
    File(Mutex<File>),
}

impl Backing {
    #[cfg(not(target_os = "horizon"))]
    fn open(file: File) -> Result<(Self, u64), FsError> {
        let len = file.metadata()?.len();
        // SAFETY: the compressed container is treated strictly as immutable read-only storage.
        let mmap = unsafe { Mmap::map(&file)? };
        Ok((Backing::Mmap(mmap), len))
    }

    #[cfg(target_os = "horizon")]
    fn open(file: File) -> Result<(Self, u64), FsError> {
        let len = file.metadata()?.len();
        Ok((Backing::File(Mutex::new(file)), len))
    }

    fn read_exact_at(&self, offset: u64, len: usize) -> Result<Vec<u8>, FsError> {
        #[cfg(not(target_os = "horizon"))]
        match self {
            Backing::Mmap(mmap) => {
                let start = usize::try_from(offset)
                    .map_err(|_| FsError::BadZ3ds("Z3DS offset overflows usize".to_owned()))?;
                let end = start
                    .checked_add(len)
                    .ok_or_else(|| FsError::BadZ3ds("Z3DS read range overflow".to_owned()))?;
                let slice = mmap.get(start..end).ok_or(FsError::Truncated {
                    offset: start,
                    len: mmap.len(),
                })?;
                Ok(slice.to_vec())
            }
        }
        #[cfg(target_os = "horizon")]
        match self {
            Backing::File(file) => {
                let mut f = file.lock().unwrap_or_else(|p| p.into_inner());
                f.seek(SeekFrom::Start(offset))?;
                let mut buf = vec![0u8; len];
                f.read_exact(&mut buf)?;
                Ok(buf)
            }
        }
    }

    fn decode_frame(
        &self,
        entry: FrameEntry,
        frame_idx: usize,
        decoder: &mut FrameDecoder,
    ) -> Result<Vec<u8>, FsError> {
        let len = entry.compressed_size as usize;
        #[cfg(not(target_os = "horizon"))]
        let compressed: &[u8] = match self {
            Backing::Mmap(mmap) => {
                let start = usize::try_from(entry.compressed_offset)
                    .map_err(|_| FsError::BadZ3ds("frame offset overflows usize".to_owned()))?;
                let end = start
                    .checked_add(len)
                    .ok_or_else(|| FsError::BadZ3ds("frame range overflow".to_owned()))?;
                mmap.get(start..end).ok_or(FsError::Truncated {
                    offset: start,
                    len: mmap.len(),
                })?
            }
        };
        #[cfg(target_os = "horizon")]
        let compressed_vec = self.read_exact_at(entry.compressed_offset, len)?;
        #[cfg(target_os = "horizon")]
        let compressed: &[u8] = &compressed_vec;

        let mut src = compressed;
        decoder
            .reset(&mut src)
            .map_err(|e| FsError::BadZ3ds(format!("zstd frame {frame_idx} header error: {e}")))?;
        let mut out = Vec::with_capacity(entry.decompressed_size as usize);
        while !decoder.is_finished() {
            decoder
                .decode_blocks(&mut src, BlockDecodingStrategy::UptoBytes(256 * 1024))
                .map_err(|e| FsError::BadZ3ds(format!("zstd frame {frame_idx} decode error: {e}")))?;
            decoder
                .collect_to_writer(&mut out)
                .map_err(|e| FsError::BadZ3ds(format!("zstd frame {frame_idx} collect error: {e}")))?;
        }
        while decoder.can_collect() > 0 {
            decoder
                .collect_to_writer(&mut out)
                .map_err(|e| FsError::BadZ3ds(format!("zstd frame {frame_idx} drain error: {e}")))?;
        }
        if out.len() != entry.decompressed_size as usize {
            return Err(FsError::BadZ3ds(format!(
                "zstd frame {frame_idx} size mismatch: expected {}, got {}",
                entry.decompressed_size,
                out.len()
            )));
        }
        Ok(out)
    }
}

struct FrameCache {
    decoder: FrameDecoder,
    entries: VecDeque<(usize, Vec<u8>)>,
    total_bytes: usize,
}

impl FrameCache {
    fn new() -> Self {
        Self {
            decoder: FrameDecoder::new(),
            entries: VecDeque::new(),
            total_bytes: 0,
        }
    }

    fn copy_from_frame(
        &mut self,
        frame_idx: usize,
        entry: FrameEntry,
        backing: &Backing,
        in_frame: usize,
        dst: &mut [u8],
    ) -> Result<usize, FsError> {
        let pos = if let Some(pos) = self.entries.iter().position(|(idx, _)| *idx == frame_idx) {
            if pos + 1 < self.entries.len() {
                let item = self.entries.remove(pos).unwrap();
                self.entries.push_back(item);
                self.entries.len() - 1
            } else {
                pos
            }
        } else {
            let data = backing.decode_frame(entry, frame_idx, &mut self.decoder)?;
            let new_len = data.len();
            while !self.entries.is_empty()
                && self.total_bytes.saturating_add(new_len) > MAX_CACHE_BYTES
            {
                if let Some((_, evicted)) = self.entries.pop_front() {
                    self.total_bytes = self.total_bytes.saturating_sub(evicted.len());
                }
            }
            self.total_bytes = self.total_bytes.saturating_add(new_len);
            self.entries.push_back((frame_idx, data));
            self.entries.len() - 1
        };
        let frame_data = &self.entries[pos].1;
        let avail = frame_data.len().saturating_sub(in_frame);
        let count = dst.len().min(avail);
        dst[..count].copy_from_slice(&frame_data[in_frame..in_frame + count]);
        Ok(count)
    }
}

/// Thread-safe random-access reader over an Azahar Z3DS container.
pub struct Z3dsReader {
    header: Z3dsHeader,
    frames: Vec<FrameEntry>,
    backing: Backing,
    cache: Mutex<FrameCache>,
}

impl Z3dsReader {
    /// Returns true when `prefix` starts with the `Z3DS` container magic.
    pub fn detect(prefix: &[u8]) -> bool {
        prefix.len() >= 4 && &prefix[..4] == Z3DS_MAGIC
    }

    /// Parses a Z3DS header and its seekable Zstd seek table from `file`.
    pub fn from_file(file: File) -> Result<Self, FsError> {
        let (backing, file_len) = Backing::open(file)?;
        if file_len < Z3DS_HEADER_SIZE as u64 {
            return Err(FsError::BadZ3ds("file smaller than 0x20-byte Z3DS header".to_owned()));
        }
        let hdr = backing.read_exact_at(0, Z3DS_HEADER_SIZE)?;
        if &hdr[..4] != Z3DS_MAGIC {
            return Err(FsError::BadMagic {
                expected: *Z3DS_MAGIC,
                got: [hdr[0], hdr[1], hdr[2], hdr[3]],
                offset: 0,
            });
        }
        let underlying_magic: [u8; 4] = hdr[4..8].try_into().unwrap();
        let version = hdr[8];
        if version != Z3DS_VERSION {
            return Err(FsError::BadZ3ds(format!("unsupported Z3DS version {version}")));
        }
        let header_size = u16::from_le_bytes([hdr[10], hdr[11]]);
        if (header_size as usize) < Z3DS_HEADER_SIZE {
            return Err(FsError::BadZ3ds(format!(
                "invalid Z3DS header_size 0x{header_size:X}"
            )));
        }
        let metadata_size = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
        let compressed_size = u64::from_le_bytes(hdr[16..24].try_into().unwrap());
        let uncompressed_size = u64::from_le_bytes(hdr[24..32].try_into().unwrap());
        let header = Z3dsHeader {
            underlying_magic,
            version,
            header_size,
            metadata_size,
            compressed_size,
            uncompressed_size,
        };

        let stream_start = (header_size as u64)
            .checked_add(metadata_size as u64)
            .ok_or_else(|| FsError::BadZ3ds("Z3DS stream offset overflow".to_owned()))?;
        let stream_end = stream_start
            .checked_add(compressed_size)
            .ok_or_else(|| FsError::BadZ3ds("Z3DS stream end overflow".to_owned()))?;
        if stream_end > file_len {
            return Err(FsError::BadZ3ds(format!(
                "Z3DS stream end 0x{stream_end:X} exceeds file length 0x{file_len:X}"
            )));
        }

        let frames = Self::parse_seek_table(&backing, stream_start, stream_end, uncompressed_size)?;

        Ok(Self {
            header,
            frames,
            backing,
            cache: Mutex::new(FrameCache::new()),
        })
    }

    fn parse_seek_table(
        backing: &Backing,
        stream_start: u64,
        stream_end: u64,
        uncompressed_size: u64,
    ) -> Result<Vec<FrameEntry>, FsError> {
        if stream_end - stream_start < SKIPPABLE_HEADER_LEN + SEEK_FOOTER_LEN {
            return Err(FsError::BadZ3ds("Z3DS seekable stream is too small for footer".to_owned()));
        }
        let footer = backing.read_exact_at(stream_end - SEEK_FOOTER_LEN, SEEK_FOOTER_LEN as usize)?;
        let num_frames = u32::from_le_bytes(footer[0..4].try_into().unwrap());
        let sfd = footer[4];
        let seek_magic = u32::from_le_bytes(footer[5..9].try_into().unwrap());
        if seek_magic != SEEK_TABLE_FOOTER_MAGIC {
            return Err(FsError::BadZ3ds(format!(
                "bad Zstd seekable magic 0x{seek_magic:08X} (expected 0x{SEEK_TABLE_FOOTER_MAGIC:08X})"
            )));
        }
        if (sfd & 0x7C) != 0 {
            return Err(FsError::BadZ3ds(format!(
                "invalid Zstd seekable descriptor flags 0x{sfd:02X}"
            )));
        }
        let has_checksum = (sfd & 0x80) != 0;
        let entry_size: u64 = if has_checksum { 12 } else { 8 };
        let payload_len = (num_frames as u64)
            .checked_mul(entry_size)
            .and_then(|n| n.checked_add(SEEK_FOOTER_LEN))
            .ok_or_else(|| FsError::BadZ3ds("Z3DS seek table size overflow".to_owned()))?;
        let total_frame_len = payload_len
            .checked_add(SKIPPABLE_HEADER_LEN)
            .ok_or_else(|| FsError::BadZ3ds("Z3DS seek table frame overflow".to_owned()))?;
        let skippable_start = stream_end
            .checked_sub(total_frame_len)
            .filter(|&start| start >= stream_start)
            .ok_or_else(|| FsError::BadZ3ds("Z3DS seek table extends before stream start".to_owned()))?;

        let table_bytes = backing.read_exact_at(
            skippable_start,
            usize::try_from(total_frame_len)
                .map_err(|_| FsError::BadZ3ds("Z3DS seek table too large".to_owned()))?,
        )?;
        let skip_magic = u32::from_le_bytes(table_bytes[0..4].try_into().unwrap());
        let skip_len = u32::from_le_bytes(table_bytes[4..8].try_into().unwrap()) as u64;
        if skip_magic != SEEK_TABLE_SKIPPABLE_MAGIC || skip_len != payload_len {
            return Err(FsError::BadZ3ds(format!(
                "invalid Zstd seekable skippable frame header (magic=0x{skip_magic:08X}, size={skip_len})"
            )));
        }

        let mut frames = Vec::with_capacity(num_frames as usize);
        let mut c_off = stream_start;
        let mut d_off = 0u64;
        let entries_raw = &table_bytes[SKIPPABLE_HEADER_LEN as usize..];
        let stride = entry_size as usize;

        for i in 0..num_frames as usize {
            let rec = &entries_raw[i * stride..i * stride + stride];
            let c_size = u32::from_le_bytes(rec[0..4].try_into().unwrap());
            let d_size = u32::from_le_bytes(rec[4..8].try_into().unwrap());
            if d_size > MAX_FRAME_DECOMPRESSED_BYTES {
                return Err(FsError::BadZ3ds(format!(
                    "Z3DS frame {i} decompressed size {d_size} exceeds limit"
                )));
            }
            let c_next = c_off
                .checked_add(c_size as u64)
                .filter(|&end| end <= skippable_start)
                .ok_or_else(|| FsError::BadZ3ds(format!("Z3DS frame {i} overflows stream")))?;
            let d_next = d_off
                .checked_add(d_size as u64)
                .ok_or_else(|| FsError::BadZ3ds(format!("Z3DS frame {i} decompressed offset overflow")))?;
            if d_size > 0 {
                if c_size == 0 {
                    return Err(FsError::BadZ3ds(format!(
                        "Z3DS frame {i} has non-zero decompressed size with 0 compressed bytes"
                    )));
                }
                frames.push(FrameEntry {
                    compressed_offset: c_off,
                    compressed_size: c_size,
                    decompressed_offset: d_off,
                    decompressed_size: d_size,
                });
            }
            c_off = c_next;
            d_off = d_next;
        }

        if d_off < uncompressed_size {
            return Err(FsError::BadZ3ds(format!(
                "Z3DS seek table covers {d_off} bytes, expected {uncompressed_size}"
            )));
        }
        Ok(frames)
    }

    pub fn header(&self) -> Z3dsHeader {
        self.header
    }

    pub fn uncompressed_size(&self) -> u64 {
        self.header.uncompressed_size
    }

    /// Reads up to `buf.len()` decompressed bytes starting at `offset`.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> usize {
        if offset >= self.header.uncompressed_size || buf.is_empty() {
            return 0;
        }
        let want = buf.len().min((self.header.uncompressed_size - offset) as usize);
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        let mut done = 0usize;
        while done < want {
            let cur = offset + done as u64;
            let idx = self
                .frames
                .partition_point(|f| f.decompressed_offset <= cur)
                .saturating_sub(1);
            let Some(&entry) = self.frames.get(idx) else {
                break;
            };
            let frame_end = entry.decompressed_offset + entry.decompressed_size as u64;
            if cur < entry.decompressed_offset || cur >= frame_end {
                break;
            }
            let in_frame = (cur - entry.decompressed_offset) as usize;
            match cache.copy_from_frame(
                idx,
                entry,
                &self.backing,
                in_frame,
                &mut buf[done..want],
            ) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(err) => {
                    log::warn!("z3ds: {err}");
                    break;
                }
            }
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RomImage, Title};

    /// Wraps `plain` in a valid multi-frame Z3DS container using real Zstd
    /// compression (`ruzstd::encoding::compress_to_vec`) and an optional
    /// metadata block + seek table (with or without frame checksums).
    fn build_z3ds(
        underlying_magic: [u8; 4],
        plain: &[u8],
        frame_size: usize,
        metadata: &[u8],
        with_checksums: bool,
    ) -> Vec<u8> {
        let mut out = vec![0u8; Z3DS_HEADER_SIZE];
        out.extend_from_slice(metadata);
        let stream_start = out.len();

        let mut table_entries: Vec<(u32, u32)> = Vec::new();
        for chunk in plain.chunks(frame_size.max(1)) {
            let comp = ruzstd::encoding::compress_to_vec(chunk, ruzstd::encoding::CompressionLevel::Fastest);
            table_entries.push((comp.len() as u32, chunk.len() as u32));
            out.extend_from_slice(&comp);
        }

        let entry_size = if with_checksums { 12usize } else { 8usize };
        let payload_len = table_entries.len() * entry_size + SEEK_FOOTER_LEN as usize;
        out.extend_from_slice(&SEEK_TABLE_SKIPPABLE_MAGIC.to_le_bytes());
        out.extend_from_slice(&(payload_len as u32).to_le_bytes());
        for &(c_sz, d_sz) in &table_entries {
            out.extend_from_slice(&c_sz.to_le_bytes());
            out.extend_from_slice(&d_sz.to_le_bytes());
            if with_checksums {
                out.extend_from_slice(&0x1234_5678u32.to_le_bytes());
            }
        }
        out.extend_from_slice(&(table_entries.len() as u32).to_le_bytes());
        out.push(if with_checksums { 0x80 } else { 0x00 });
        out.extend_from_slice(&SEEK_TABLE_FOOTER_MAGIC.to_le_bytes());

        let compressed_size = (out.len() - stream_start) as u64;
        let uncompressed_size = plain.len() as u64;
        out[0..4].copy_from_slice(Z3DS_MAGIC);
        out[4..8].copy_from_slice(&underlying_magic);
        out[8] = Z3DS_VERSION;
        out[9] = 0;
        out[10..12].copy_from_slice(&(Z3DS_HEADER_SIZE as u16).to_le_bytes());
        out[12..16].copy_from_slice(&(metadata.len() as u32).to_le_bytes());
        out[16..24].copy_from_slice(&compressed_size.to_le_bytes());
        out[24..32].copy_from_slice(&uncompressed_size.to_le_bytes());
        out
    }

    fn ncsd_with_single_ncch(ncch: &[u8]) -> Vec<u8> {
        let ncch_offset = 0x4000usize;
        let mut out = vec![0u8; ncch_offset + ncch.len()];
        out[0x100..0x104].copy_from_slice(b"NCSD");
        let total_units = (out.len() as u32) / 0x200;
        out[0x104..0x108].copy_from_slice(&total_units.to_le_bytes());
        out[0x120..0x124].copy_from_slice(&((ncch_offset / 0x200) as u32).to_le_bytes());
        out[0x124..0x128].copy_from_slice(&((ncch.len() / 0x200) as u32).to_le_bytes());
        out[ncch_offset..ncch_offset + ncch.len()].copy_from_slice(ncch);
        out
    }

    #[test]
    fn reads_across_multi_frame_z3ds_with_metadata_and_checksum_table() {
        let mut plain = vec![0u8; 40_000];
        for (i, b) in plain.iter_mut().enumerate() {
            *b = ((i * 31) ^ (i >> 5)) as u8;
        }
        let z3ds = build_z3ds(*b"NCSD", &plain, 4096, &[0xAAu8; 64], true);
        let path = crate::testing::write("z3ds", "multi.zcci", &z3ds);
        let reader = Z3dsReader::from_file(File::open(&path).unwrap()).unwrap();
        assert_eq!(reader.header().underlying_magic, *b"NCSD");
        assert_eq!(reader.uncompressed_size(), plain.len() as u64);

        // Read spanning 3 frame boundaries in reverse and forward order.
        let mut slice = vec![0u8; 10_000];
        assert_eq!(reader.read_at(3500, &mut slice), 10_000);
        assert_eq!(slice, plain[3500..13_500]);

        // Read at EOF clamps cleanly to remaining bytes.
        let mut tail = vec![0u8; 1024];
        assert_eq!(reader.read_at(plain.len() as u64 - 200, &mut tail), 200);
        assert_eq!(&tail[..200], &plain[plain.len() - 200..]);
        assert_eq!(reader.read_at(plain.len() as u64, &mut tail), 0);

        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn title_load_and_romfs_reads_work_transparently_through_zcci() {
        let big_asset: Vec<u8> = (0..32_768).map(|i| (i * 17 + 3) as u8).collect();
        let ncch = crate::testing::ncch(
            0x0004_0000_0003_0100,
            Some(&[0x12, 0x34, 0x56, 0x78]),
            &[("us/hello.txt", b"kiu-zcci-ok"), ("us/big.bin", &big_asset)],
        );
        let cci = ncsd_with_single_ncch(&ncch);
        let zcci = build_z3ds(*b"NCSD", &cci, 4096, b"AzaharZ3DS\0\0\0\0\0\0", false);
        let path = crate::testing::write("z3ds", "game.zcci", &zcci);

        let image = RomImage::open(&path).unwrap();
        assert_eq!(image.len(), cci.len());
        let title = Title::load(&path).unwrap();
        assert_eq!(title.program_id(), 0x0004_0000_0003_0100);
        assert_eq!(title.code().unwrap(), vec![0x12, 0x34, 0x56, 0x78]);

        let romfs = title.romfs.as_ref().unwrap();
        let small = romfs.lookup("us/hello.txt").unwrap();
        let mut small_buf = vec![0u8; small.data_size as usize];
        assert_eq!(
            title.image().read_at(romfs.file_data_offset(&small), &mut small_buf),
            small_buf.len()
        );
        assert_eq!(&small_buf, b"kiu-zcci-ok");

        let big = romfs.lookup("us/big.bin").unwrap();
        let mut big_buf = vec![0u8; big.data_size as usize];
        assert_eq!(
            title.image().read_at(romfs.file_data_offset(&big), &mut big_buf),
            big_buf.len()
        );
        assert_eq!(big_buf, big_asset);

        std::fs::remove_file(path).unwrap();
    }

    /// a .zcci checks against the hashes of the cartridge inside it, read
    /// through the compressed frames, damage and all.
    #[test]
    fn a_zcci_is_verified_through_its_frames() {
        use crate::verify::{Progress, Status};
        let asset: Vec<u8> = (0..60_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let ncch = crate::testing::hashed_ncch(0x0004_0000_0003_0100, &[0x5A; 2048], &[("us/sound/voice.bcstm", &asset)]);
        let mut cci = ncsd_with_single_ncch(&ncch);
        for (name, damaged) in [("good", false), ("damaged", true)] {
            if damaged {
                let len = cci.len();
                cci[len / 2] ^= 0x10;
            }
            let zcci = build_z3ds(*b"NCSD", &cci, 4096, &[], false);
            let path = crate::testing::write("z3ds-verify", &format!("{name}.zcci"), &zcci);
            let report = Title::load(&path).unwrap().verify(&Progress::default());
            std::fs::remove_file(path).unwrap();
            assert_eq!(report.is_good(), !damaged, "{name}: {report:?}");
            assert_eq!(report.is_damaged(), damaged, "{name}: {report:?}");
            if damaged {
                assert!(report.parts.iter().any(|p| p.status == Status::Bad));
            }
        }
    }

    #[test]
    fn rejects_invalid_z3ds_headers_and_seek_tables() {
        let valid = build_z3ds(*b"NCSD", b"hello z3ds world", 8, &[], false);

        for (tag, mutate) in [
            ("version", Box::new(|d: &mut Vec<u8>| d[8] = 2) as Box<dyn Fn(&mut Vec<u8>)>),
            ("seek_magic", Box::new(|d: &mut Vec<u8>| {
                let n = d.len();
                d[n - 1] ^= 0xFF;
            })),
            ("skippable_magic", Box::new(|d: &mut Vec<u8>| {
                // Skip back past 9-byte footer + 16-byte seek table to skippable magic.
                let pos = d.len() - 9 - 2 * 8 - 8;
                d[pos] ^= 0x01;
            })),
            ("truncated", Box::new(|d: &mut Vec<u8>| d.truncate(40))),
        ] {
            let mut bad = valid.clone();
            mutate(&mut bad);
            let path = crate::testing::write("z3ds-bad", &format!("{tag}.zcci"), &bad);
            let res = Z3dsReader::from_file(File::open(&path).unwrap());
            std::fs::remove_file(path).unwrap();
            assert!(res.is_err(), "expected {tag} corruption to fail");
        }
    }
}
