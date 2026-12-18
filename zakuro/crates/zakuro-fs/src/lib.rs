//! ROM container parsing, NCSD cartridge images, CIA archives, NCCH
//! partitions, ExeFS, RomFS and the BLZ compression the CTR SDK applies to
//! .code.

pub mod cia;
pub mod dlp;
pub mod exefs;
pub mod layered;
pub mod lz77;
pub mod ncch;
pub mod ncsd;
pub mod patch;
mod reader;
pub mod romfs;
pub mod romfs_build;
pub mod verify;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod z3ds;

use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(not(target_os = "horizon"))]
use memmap2::Mmap;

pub use cia::{version_name, Cia, Content, TitleKind};
pub use exefs::ExeFs;
pub use ncch::{CodeSetInfo, ExHeader, MemoryType, NcchHeader, SystemMode};
pub use ncsd::Ncsd;
pub use romfs::RomFs;

#[derive(Debug, thiserror::Error)]
pub enum FsError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("bad magic at 0x{offset:X}: expected {expected:?}, got {got:?}")]
    BadMagic {
        expected: [u8; 4],
        got: [u8; 4],
        offset: usize,
    },

    #[error("read past end of data: offset 0x{offset:X} in a {len}-byte region")]
    Truncated { offset: usize, len: usize },

    #[error("unrecognized ROM format")]
    UnknownFormat,

    #[error("cartridge has no executable partition")]
    NoExecutablePartition,

    #[error("this NCCH is encrypted (crypto method 0x{0:02X}); Zakuro needs a decrypted dump")]
    Encrypted(u8),

    #[error("this .cia is encrypted; Zakuro needs a decrypted one")]
    EncryptedCia,

    #[error("this .cia is {0}, not a game")]
    NotAGame(&'static str),

    #[error("malformed CIA: {0}")]
    BadCia(&'static str),

    #[error("the RomFS can't be read, the dump is still partly encrypted or damaged: {0}")]
    UnreadableRomFs(String),

    #[error("ExeFS has no .code section")]
    NoCode,

    #[error("malformed BLZ stream: {0}")]
    BadLz77(&'static str),

    #[error("malformed RomFS: {0}")]
    BadRomFs(&'static str),

    #[error("path not found in RomFS: {0}")]
    PathNotFound(String),

    #[error("malformed patch: {0}")]
    BadPatch(&'static str),

    #[error("the patch is for another version of the file")]
    PatchMismatch,

    #[error("malformed Z3DS container: {0}")]
    BadZ3ds(String),
}

enum ImageBacking {
    #[cfg(not(target_os = "horizon"))]
    Mmap(Mmap),
    Z3ds {
        head: Vec<u8>,
        reader: z3ds::Z3dsReader,
    },
    #[cfg(target_os = "horizon")]
    HorizonFile {
        head: Vec<u8>,
        cache: std::sync::Mutex<horizon::RomCache>,
        len: u64,
    },
}

/// a memory-mapped (or seekable-Zstd Z3DS) ROM file. Games are up to 4 GiB, so
/// nothing is read eagerly.
///
/// For Z3DS (`.zcci`, `.zcxi`, `.zcia`) and on Horizon, the image keeps only
/// its head in memory — headers, ExHeader, ExeFS, and RomFS directory/file
/// tables — and decodes/reads file data lazily via `read_at`.
pub struct RomImage {
    path: PathBuf,
    backing: ImageBacking,
}

impl std::fmt::Debug for RomImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RomImage").field("path", &self.path).field("len", &self.len()).finish()
    }
}

fn compute_head_len(
    read_slice: impl Fn(u64, usize) -> Vec<u8>,
    len: u64,
    dialogue_preload: u64,
    full_without_romfs: bool,
) -> Result<u64, FsError> {
    if len <= 32 * 1024 * 1024 {
        return Ok(len);
    }
    let start = read_slice(0, 0x4000);
    let ncch_offset = if Ncsd::detect(&start) {
        Ncsd::parse(&start)?.executable_partition()?.offset
    } else if Cia::detect(&start) {
        let r = reader::Reader::new(&start);
        let align = |n: u64| n.next_multiple_of(0x40);
        let certs = r.u32(0x08)? as u64;
        let ticket = r.u32(0x0C)? as u64;
        let tmd_size = r.u32(0x10)? as u64;
        let contents_offset = align(align(align(align(0x2020) + certs) + ticket) + tmd_size);
        let header_len = usize::try_from(contents_offset)
            .unwrap_or(usize::MAX)
            .min(16 * 1024 * 1024);
        let cia_hdr = read_slice(0, header_len);
        let cia = Cia::read(&cia_hdr)?;
        match cia.executable() {
            Some((offset, _)) => offset,
            None => return Ok(contents_offset.min(len)),
        }
    } else if NcchHeader::detect(&start) {
        0
    } else {
        return Ok(if full_without_romfs { len } else { len.min(64 * 1024 * 1024) });
    };
    let ncch = NcchHeader::parse(&read_slice(ncch_offset, NcchHeader::SIZE))?;
    let min_exec = (ncch_offset + ncch.exefs_offset + ncch.exefs_size)
        .max(ncch_offset + NcchHeader::SIZE as u64 + ncch.exheader_size as u64);
    if !ncch.has_romfs() {
        return Ok(if full_without_romfs { len } else { min_exec.min(len) });
    }
    let romfs = ncch_offset + ncch.romfs_offset;
    let level3 = romfs + RomFs::level3_offset(&read_slice(romfs, 0x1000))?;
    let header = read_slice(level3, 0x28);
    let word = header
        .get(0x24..0x28)
        .ok_or(FsError::Truncated { offset: 0x24, len: header.len() })?;
    let file_data = u32::from_le_bytes(word.try_into().unwrap()) as u64;
    Ok(min_exec.max(level3 + file_data + dialogue_preload).min(len))
}

impl RomImage {
    pub fn open(path: impl AsRef<Path>) -> Result<RomImage, FsError> {
        use std::io::{Read, Seek, SeekFrom};

        let path = path.as_ref().to_path_buf();
        let mut file = std::fs::File::open(&path)?;
        let mut magic = [0u8; 4];
        let is_z3ds = file.read(&mut magic).is_ok_and(|n| n == 4 && z3ds::Z3dsReader::detect(&magic));
        file.seek(SeekFrom::Start(0))?;

        if is_z3ds {
            let started = std::time::Instant::now();
            let reader = z3ds::Z3dsReader::from_file(file)?;
            let len = reader.uncompressed_size();
            let head_len = compute_head_len(
                |offset, count| {
                    let mut buf = vec![0u8; count];
                    let got = reader.read_at(offset, &mut buf);
                    buf.truncate(got);
                    buf
                },
                len,
                0,
                false,
            )?;
            let mut head = vec![0u8; head_len as usize];
            let got = reader.read_at(0, &mut head);
            if got != head.len() {
                return Err(FsError::Truncated { offset: got, len: head.len() });
            }
            log::info!(
                "rom (z3ds): {} MiB uncompressed, {} KiB head cached in {:.0} ms",
                len >> 20,
                head_len >> 10,
                started.elapsed().as_secs_f64() * 1000.0,
            );
            return Ok(RomImage {
                path,
                backing: ImageBacking::Z3ds { head, reader },
            });
        }

        #[cfg(not(target_os = "horizon"))]
        {
            // SAFETY: the ROM is a regular file we only ever read.
            let map = unsafe { Mmap::map(&file)? };
            Ok(RomImage { path, backing: ImageBacking::Mmap(map) })
        }

        #[cfg(target_os = "horizon")]
        {
            let started = std::time::Instant::now();
            let len = file.metadata()?.len();
            let cache = std::sync::Mutex::new(horizon::RomCache::new(file));
            let head_len = compute_head_len(
                |offset, count| horizon::read(&cache, offset, count),
                len,
                48 * 1024 * 1024,
                true,
            )?;
            let mut head = vec![0u8; head_len as usize];
            // Read head directly into RAM in one sequential pass instead of routing
            // through RomCache, avoiding 61+ MiB of duplicate cached chunks and
            // hundreds of redundant seek+read syscalls on boot.
            let got = horizon::read_direct(&cache, 0, &mut head);
            if got != head.len() {
                return Err(FsError::Truncated { offset: got, len: head.len() });
            }
            log::info!(
                "rom: {} MiB, {} KiB of it kept in memory in {:.0} ms",
                len >> 20,
                head_len >> 10,
                started.elapsed().as_secs_f64() * 1000.0,
            );
            Ok(RomImage { path, backing: ImageBacking::HorizonFile { head, cache, len } })
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// the image's bytes; for Z3DS and on Horizon only its head (see the type).
    pub fn data(&self) -> &[u8] {
        match &self.backing {
            #[cfg(not(target_os = "horizon"))]
            ImageBacking::Mmap(map) => map,
            ImageBacking::Z3ds { head, .. } => head,
            #[cfg(target_os = "horizon")]
            ImageBacking::HorizonFile { head, .. } => head,
        }
    }

    /// copies the bytes at offset into buf, how many there were.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> usize {
        match &self.backing {
            #[cfg(not(target_os = "horizon"))]
            ImageBacking::Mmap(map) => {
                let Some(src) = usize::try_from(offset).ok().and_then(|start| map.get(start..)) else {
                    return 0;
                };
                let count = buf.len().min(src.len());
                buf[..count].copy_from_slice(&src[..count]);
                count
            }
            ImageBacking::Z3ds { head, reader } => {
                if offset
                    .checked_add(buf.len() as u64)
                    .is_some_and(|end| end <= head.len() as u64)
                {
                    let start = offset as usize;
                    buf.copy_from_slice(&head[start..start + buf.len()]);
                    return buf.len();
                }
                reader.read_at(offset, buf)
            }
            #[cfg(target_os = "horizon")]
            ImageBacking::HorizonFile { head, cache, .. } => {
                if offset
                    .checked_add(buf.len() as u64)
                    .is_some_and(|end| end <= head.len() as u64)
                {
                    let start = offset as usize;
                    buf.copy_from_slice(&head[start..start + buf.len()]);
                    return buf.len();
                }
                horizon::read_at(cache, offset, buf)
            }
        }
    }

    /// the whole file's length.
    pub fn len(&self) -> usize {
        match &self.backing {
            #[cfg(not(target_os = "horizon"))]
            ImageBacking::Mmap(map) => map.len(),
            ImageBacking::Z3ds { reader, .. } => reader.uncompressed_size() as usize,
            #[cfg(target_os = "horizon")]
            ImageBacking::HorizonFile { len, .. } => *len as usize,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(target_os = "horizon")]
mod horizon {
    use std::fs::File;
    use std::io::{Read, Seek, SeekFrom};
    use std::sync::Mutex;

    const CHUNK_SIZE: usize = 256 * 1024;
    const NUM_CHUNKS: usize = 2048; // 512 MiB cache

    struct CacheEntry {
        offset: u64,
        len: usize,
        data: Box<[u8; CHUNK_SIZE]>,
    }

    pub struct RomCache {
        file: File,
        cursor: Option<u64>,
        chunks: Vec<Option<CacheEntry>>,
    }

    impl RomCache {
        pub fn new(file: File) -> Self {
            let mut chunks = Vec::with_capacity(NUM_CHUNKS);
            chunks.resize_with(NUM_CHUNKS, || None);
            RomCache { file, cursor: Some(0), chunks }
        }

        fn read_direct(&mut self, offset: u64, buf: &mut [u8]) -> usize {
            if self.cursor != Some(offset) {
                if let Err(e) = self.file.seek(SeekFrom::Start(offset)) {
                    log::warn!("rom: seek to 0x{offset:X} failed, {e}");
                    self.cursor = None;
                    return 0;
                }
                self.cursor = Some(offset);
            }
            let mut done = 0;
            while done < buf.len() {
                match self.file.read(&mut buf[done..]) {
                    Ok(0) => break,
                    Ok(n) => done += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        log::warn!("rom: read of {} bytes at 0x{:X} failed, {e}", buf.len(), offset + done as u64);
                        self.cursor = None;
                        return done;
                    }
                }
            }
            self.cursor = Some(offset + done as u64);
            done
        }
    }

    /// reads directly from the underlying file without populating the chunk cache.
    pub fn read_direct(cache: &Mutex<RomCache>, offset: u64, buf: &mut [u8]) -> usize {
        if buf.is_empty() {
            return 0;
        }
        let mut state = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.read_direct(offset, buf)
    }

    /// reads at offset until buf is full or the file ends, how much it read.
    pub fn read_at(cache: &Mutex<RomCache>, offset: u64, buf: &mut [u8]) -> usize {
        if buf.is_empty() {
            return 0;
        }

        let mut state = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

        let mut total = 0;
        while total < buf.len() {
            let cur_offset = offset + total as u64;
            let chunk_base = cur_offset & !(CHUNK_SIZE as u64 - 1);
            let in_chunk = (cur_offset - chunk_base) as usize;
            let to_read = (buf.len() - total).min(CHUNK_SIZE - in_chunk);
            let slot_idx = ((chunk_base / CHUNK_SIZE as u64) as usize) % NUM_CHUNKS;

            let in_cache = match &state.chunks[slot_idx] {
                Some(entry) if entry.offset == chunk_base => true,
                _ => false,
            };

            if !in_cache {
                let mut entry = state.chunks[slot_idx].take().unwrap_or_else(|| CacheEntry {
                    offset: 0,
                    len: 0,
                    data: Box::new([0u8; CHUNK_SIZE]),
                });
                entry.offset = chunk_base;
                let read_len = state.read_direct(chunk_base, &mut *entry.data);
                entry.len = read_len;
                state.chunks[slot_idx] = Some(entry);
            }

            let entry = state.chunks[slot_idx].as_ref().unwrap();
            let available = entry.len.saturating_sub(in_chunk);
            let count = to_read.min(available);
            if count == 0 {
                break;
            }
            buf[total..total + count].copy_from_slice(&entry.data[in_chunk..in_chunk + count]);
            total += count;
            if count < to_read {
                break;
            }
        }
        total
    }

    pub fn read(cache: &Mutex<RomCache>, offset: u64, len: usize) -> Vec<u8> {
        let mut buf = vec![0u8; len];
        let got = read_at(cache, offset, &mut buf);
        buf.truncate(got);
        buf
    }
}

/// a loaded title, the executable NCCH of a cartridge, with its headers parsed
/// and its filesystems located.
pub struct Title {
    image: Arc<RomImage>,
    /// offset of the CXI inside the image.
    ncch_offset: u64,
    pub ncch: NcchHeader,
    pub exheader: ExHeader,
    pub exefs: ExeFs,
    exefs_offset: u64,
    pub romfs: Option<RomFs>,
    /// the RomFS with mods over it, when there are any.
    pub layered: Option<std::sync::Arc<layered::Layered>>,
    /// the update installed for it, whose code and exheader it runs.
    update: Option<Box<Update>>,
}

/// a game's update, the code, exheader and data that take the place of the
/// game's own, from the update's CIA.
pub struct Update {
    pub title: Title,
    pub title_id: u64,
    pub version: u16,
}

impl Update {
    pub fn load(path: impl AsRef<Path>) -> Result<Update, FsError> {
        let image = Arc::new(RomImage::open(path)?);
        if !Cia::detect(image.data()) {
            return Err(FsError::BadCia("an update comes as a CIA"));
        }
        let cia = Cia::read(image.data())?;
        if cia.kind() != TitleKind::Update {
            return Err(FsError::BadCia("it is not an update"));
        }
        let content = cia.content(0).ok_or(FsError::NoExecutablePartition)?;
        let offset = content.offset.ok_or(FsError::NoExecutablePartition)?;
        if content.encrypted() {
            return Err(FsError::EncryptedCia);
        }
        let title = Title::from_image(image, offset)?;
        Ok(Update { title, title_id: cia.title_id, version: cia.version })
    }
}

/// downloadable content, from its CIA, contents of data a game opens by
/// their index, each an NCCH with a RomFS.
pub struct Dlc {
    image: Arc<RomImage>,
    pub title_id: u64,
    pub version: u16,
    /// every content its TMD lists, those the file holds with a place.
    pub contents: Vec<Content>,
}

impl Dlc {
    pub fn load(path: impl AsRef<Path>) -> Result<Dlc, FsError> {
        let image = Arc::new(RomImage::open(path)?);
        if !Cia::detect(image.data()) {
            return Err(FsError::BadCia("DLC comes as a CIA"));
        }
        let cia = Cia::read(image.data())?;
        if cia.kind() != TitleKind::Dlc {
            return Err(FsError::BadCia("it is not DLC"));
        }
        if cia.contents.iter().any(|content| content.offset.is_some() && content.encrypted()) {
            return Err(FsError::EncryptedCia);
        }
        Ok(Dlc { image, title_id: cia.title_id, version: cia.version, contents: cia.contents })
    }

    pub fn image(&self) -> Arc<RomImage> {
        self.image.clone()
    }

    /// where the RomFS of the content of an index lies in the file, the
    /// window a game reads it through, none when the file leaves the content
    /// out or it has no RomFS it can read.
    pub fn romfs(&self, index: u16) -> Option<(u64, u64)> {
        let offset = self.contents.iter().find(|content| content.index == index)?.offset?;
        let data = self.image.data();
        let ncch = NcchHeader::parse(data.get(offset as usize..)?).ok()?;
        if !ncch.has_romfs() || (!ncch.is_decrypted() && ncch.crypto_method() != 0) {
            return None;
        }
        let romfs = RomFs::parse(data, offset + ncch.romfs_offset).ok()?;
        Some((romfs.base, (offset + ncch.romfs_offset + ncch.romfs_size).saturating_sub(romfs.base)))
    }
}

impl Title {
    pub fn load(path: impl AsRef<Path>) -> Result<Title, FsError> {
        let image = Arc::new(RomImage::open(path)?);
        let data = image.data();

        let ncch_offset = if Ncsd::detect(data) {
            let ncsd = Ncsd::parse(data)?;
            log::info!(
                "NCSD cartridge, media id {:016X}, image size {} MiB",
                ncsd.media_id,
                ncsd.image_size / (1024 * 1024)
            );
            ncsd.executable_partition()?.offset
        } else if Cia::detect(data) {
            let cia = Cia::parse(data)?;
            log::info!("CIA archive, title {:016X}", cia.title_id);
            cia.executable().ok_or(FsError::NoExecutablePartition)?.0
        } else if NcchHeader::detect(data) {
            0
        } else {
            return Err(FsError::UnknownFormat);
        };
        Title::from_image(image, ncch_offset)
    }

    /// the title whose NCCH is at ncch_offset in image.
    fn from_image(image: Arc<RomImage>, ncch_offset: u64) -> Result<Title, FsError> {
        let data = image.data();
        let ncch_data = data.get(ncch_offset as usize..).ok_or(FsError::NoExecutablePartition)?;
        let ncch = NcchHeader::parse(ncch_data)?;

        if !ncch.is_decrypted() && ncch.crypto_method() != 0 {
            return Err(FsError::Encrypted(ncch.crypto_method()));
        }

        // Pre-7.x games (like Kid Icarus: Uprising) use crypto_method 0x00 (Slot 0x2C), so
        // `!ncch.is_decrypted()` alone may still be an encrypted dump (while some plaintext
        // tools omit the NoCrypto flag). If ExHeader, ExeFS, or RomFS fails to parse when
        // NoCrypto is clear, report `FsError::Encrypted` instead of a cryptic magic error.
        let encrypted_flag = !ncch.is_decrypted();
        let exheader_raw = ncch_data
            .get(NcchHeader::SIZE..NcchHeader::SIZE + ExHeader::HASHED_SIZE)
            .ok_or(FsError::NoExecutablePartition)?;
        let exheader = ExHeader::parse(exheader_raw).map_err(|err| {
            if encrypted_flag {
                FsError::Encrypted(ncch.crypto_method())
            } else {
                err
            }
        })?;

        let exefs_offset = ncch_offset + ncch.exefs_offset;
        let exefs_slice = data.get(exefs_offset as usize..).ok_or(FsError::NoExecutablePartition)?;
        let exefs = ExeFs::parse(exefs_slice).map_err(|err| {
            if encrypted_flag {
                FsError::Encrypted(ncch.crypto_method())
            } else {
                err
            }
        })?;

        // a game reads its data from the RomFS, without one that reads it
        // stops on its first file
        let romfs = if ncch.has_romfs() {
            let fs = RomFs::parse(data, ncch_offset + ncch.romfs_offset).map_err(|error| {
                if encrypted_flag {
                    FsError::Encrypted(ncch.crypto_method())
                } else {
                    FsError::UnreadableRomFs(error.to_string())
                }
            })?;
            Some(fs)
        } else {
            None
        };

        Ok(Title {
            image,
            ncch_offset,
            ncch,
            exheader,
            exefs,
            exefs_offset,
            romfs,
            layered: None,
            update: None,
        })
    }

    /// runs the update's code and exheader from now on, and has its RomFS
    /// for the game to open besides its own.
    pub fn attach_update(&mut self, update: Update) {
        self.exheader = update.title.exheader.clone();
        self.update = Some(Box::new(update));
    }

    pub fn update(&self) -> Option<&Update> {
        self.update.as_deref()
    }

    pub fn update_mut(&mut self) -> Option<&mut Update> {
        self.update.as_deref_mut()
    }

    /// the image the title is read from, to read it elsewhere.
    pub fn shared_image(&self) -> Arc<RomImage> {
        self.image.clone()
    }

    /// the exheader's bytes that describe the program, the update's when
    /// there is one.
    pub fn exheader_bytes(&self) -> &[u8] {
        if let Some(update) = &self.update {
            return update.title.exheader_bytes();
        }
        let start = self.ncch_offset as usize + NcchHeader::SIZE;
        &self.image.data()[start..start + ExHeader::HASHED_SIZE]
    }

    /// lays the mod in dir over the RomFS. what it changed, when it changed
    /// anything.
    pub fn lay_mods(&mut self, dir: &Path) -> Result<Option<layered::Changes>, FsError> {
        self.lay_mods_many(&[dir.to_path_buf()])
    }

    /// lays multiple mod directories over the RomFS in priority order
    /// (`dirs[0]` has highest priority). what they changed, when anything
    /// changed.
    pub fn lay_mods_many(&mut self, dirs: &[PathBuf]) -> Result<Option<layered::Changes>, FsError> {
        let Some(romfs) = &self.romfs else {
            return Ok(None);
        };
        let layered = layered::Layered::new_many_image(romfs, &self.image, dirs)?;
        let changes = layered.as_ref().map(|layered| layered.changes);
        self.layered = layered.map(std::sync::Arc::new);
        Ok(changes)
    }

    /// Summary of active RomFS mod changes overlaid on this title, if any.
    pub fn layered_changes(&self) -> Option<layered::Changes> {
        self.layered.as_ref().map(|l| l.changes)
    }

    pub fn image(&self) -> &RomImage {
        &self.image
    }

    pub fn ncch_offset(&self) -> u64 {
        self.ncch_offset
    }

    /// raw bytes of an ExeFS entry, from the update when it has it.
    pub fn exefs_file(&self, name: &str) -> Option<&[u8]> {
        if let Some(file) = self.update.as_ref().and_then(|update| update.title.exefs_file(name)) {
            return Some(file);
        }
        let entry = self.exefs.find(name)?;
        let start = (self.exefs_offset + exefs::HEADER_SIZE + entry.offset) as usize;
        let end = start.checked_add(entry.size as usize)?;
        self.image.data().get(start..end)
    }

    /// the executable image, decompressed if the exheader says it is BLZ'd,
    /// the update's when there is one.
    pub fn code(&self) -> Result<Vec<u8>, FsError> {
        if let Some(update) = &self.update {
            return update.title.code();
        }
        let raw = self.exefs_file(".code").ok_or(FsError::NoCode)?;
        if self.exheader.compress_code {
            lz77::decompress(raw)
        } else {
            Ok(raw.to_vec())
        }
    }

    /// reads len bytes at offset from a RomFS file.
    pub fn read_romfs(&self, file: &romfs::FileEntry, offset: u64, len: usize) -> Option<&[u8]> {
        let fs = self.romfs.as_ref()?;
        if offset >= file.data_size {
            return Some(&[]);
        }
        let avail = (file.data_size - offset) as usize;
        let len = len.min(avail);
        let start = (fs.file_data_offset(file) + offset) as usize;
        self.image.data().get(start..start.checked_add(len)?)
    }

    /// Verifies in O(metadata) (< 1 ms) that the backing ROM image actually
    /// holds all RomFS file data referenced by its metadata table, plus a
    /// 16-byte tail probe to catch truncated compressed (`.zcci` / Z3DS)
    /// streams whose header still claims the full uncompressed size.
    ///
    /// Validly trimmed `.3ds`/`.cci` cartridges pass because proper trimmers
    /// only strip trailing `0xFF` padding past the highest RomFS file end.
    /// Returns `Err((actual_readable_bytes, required_bytes))` when truncated.
    pub fn validate_romfs_integrity(&self) -> Result<(), (u64, u64)> {
        let Some(romfs) = &self.romfs else {
            return Ok(());
        };
        let required = romfs.max_file_end();
        let actual = self.image.len() as u64;
        if actual < required {
            return Err((actual, required));
        }
        if required > 0 {
            let probe_len = required.min(16) as usize;
            let probe_off = required - probe_len as u64;
            let mut probe = [0u8; 16];
            let got = self.image.read_at(probe_off, &mut probe[..probe_len]);
            if got != probe_len {
                return Err((probe_off + got as u64, required));
            }
        }
        Ok(())
    }

    pub fn program_id(&self) -> u64 {
        self.ncch.program_id
    }

    /// human-readable one-liner for the log banner.
    pub fn describe(&self) -> String {
        format!(
            "{} [{}] title={:016X} v{}",
            self.exheader.title, self.ncch.product_code, self.ncch.program_id, self.ncch.version
        )
    }
}

#[cfg(test)]
mod addon_tests {
    use super::*;
    use crate::testing::{cia, ncch, write};

    const GAME: u64 = 0x0004_0000_00AB_CD00;
    const UPDATE: u64 = 0x0004_000E_00AB_CD00;
    const DLC: u64 = 0x0004_008C_00AB_CD00;

    /// a game runs its update's code and exheader, and has the update's
    /// RomFS besides its own.
    #[test]
    fn a_game_runs_its_updates_code() {
        let game = write("update", "game.cxi", &ncch(GAME, Some(&[1; 8]), &[("a.bin", b"game")]));
        let update = write("update", "update.cia", &cia(UPDATE, 0x0410, &[(0, Some(&ncch(UPDATE, Some(&[2; 12]), &[("a.bin", b"update")])))]));
        let mut title = Title::load(&game).unwrap();
        let loaded = Update::load(&update).unwrap();
        assert_eq!((loaded.title_id, loaded.version), (UPDATE, 0x0410));
        title.attach_update(loaded);
        assert_eq!(title.code().unwrap(), vec![2; 12]);
        assert_eq!(title.exheader.text.size, 12);
        assert_eq!(title.program_id(), GAME);
        let update_romfs = title.update().unwrap().title.romfs.as_ref().unwrap();
        assert!(update_romfs.lookup("a.bin").is_ok());
        assert!(title.romfs.as_ref().unwrap().lookup("a.bin").is_ok());
        assert!(Update::load(&game).is_err(), "a game is not an update");
        std::fs::remove_file(game).unwrap();
        std::fs::remove_file(update).unwrap();
    }

    /// DLC lists every content its TMD has, and the RomFS of each it holds
    /// reads by its index.
    #[test]
    fn dlc_contents_open_by_their_index() {
        let first = ncch(DLC, None, &[("quests/1.bin", b"one")]);
        let third = ncch(DLC, None, &[("quests/3.bin", b"three")]);
        let path = write("dlc", "dlc.cia", &cia(DLC, 3, &[(0, Some(&first)), (1, None), (2, Some(&third))]));
        let dlc = Dlc::load(&path).unwrap();
        assert_eq!((dlc.title_id, dlc.version, dlc.contents.len()), (DLC, 3, 3));
        assert!(dlc.romfs(1).is_none(), "the file leaves content 1 out");
        let image = dlc.image();
        for (index, path, data) in [(0, "quests/1.bin", &b"one"[..]), (2, "quests/3.bin", b"three")] {
            let (offset, size) = dlc.romfs(index).unwrap();
            let window = &image.data()[offset as usize..(offset + size) as usize];
            let romfs = RomFs::parse_level3(window, 0).unwrap();
            let file = romfs.lookup(path).unwrap();
            let at = romfs.file_data_offset(&file) as usize;
            assert_eq!(&window[at..at + file.data_size as usize], data);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn validate_romfs_integrity_passes_complete_and_trimmed_and_rejects_truncated() {
        let payload = vec![0x5Au8; 64 * 1024];
        let full = ncch(GAME, Some(&[1; 8]), &[("movie/S01.moflex", &payload)]);
        let full_path = write("romfs_integrity", "full.cxi", &full);
        let title = Title::load(&full_path).unwrap();
        assert!(title.validate_romfs_integrity().is_ok());
        let max_end = title.romfs.as_ref().unwrap().max_file_end() as usize;
        assert!(max_end <= full.len());

        // Validly trimmed right at max_file_end (stripping trailing padding only) must still pass.
        let trimmed_path = write("romfs_integrity", "trimmed.cxi", &full[..max_end]);
        let trimmed_title = Title::load(&trimmed_path).unwrap();
        assert!(trimmed_title.validate_romfs_integrity().is_ok());

        // Truncating 16 KiB before max_file_end must be detected immediately.
        let trunc_len = max_end - 16 * 1024;
        let trunc_path = write("romfs_integrity", "trunc.cxi", &full[..trunc_len]);
        let trunc_title = Title::load(&trunc_path).unwrap();
        assert_eq!(
            trunc_title.validate_romfs_integrity(),
            Err((trunc_len as u64, max_end as u64))
        );

        std::fs::remove_file(full_path).unwrap();
        std::fs::remove_file(trimmed_path).unwrap();
        std::fs::remove_file(trunc_path).unwrap();
    }
}
