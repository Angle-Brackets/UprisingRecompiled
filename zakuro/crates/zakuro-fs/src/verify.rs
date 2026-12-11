//! checks a title against the SHA-256 hashes its NCCH carries: the
//! exheader's, the ExeFS's and each of its files', and the RomFS's whole
//! IVFC hash tree down to every block of the game's data. that tells a
//! damaged dump or copy from a good one, whatever the container (.3ds,
//! .cci, .cia, .zcci), and names the files the damage falls in.
//!
//! the hashes are of the decrypted data, which is what a decrypted dump
//! holds, and tools that rebuild a RomFS (an undub, a patched ROM) write
//! them anew, so a good modified ROM passes too.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use crate::{RomImage, Title};

/// damaged files named in a report, past which only the count goes on.
pub const MAX_LISTED_FILES: usize = 24;

/// how far a check got, shared with whoever shows it. done and total are
/// bytes hashed.
#[derive(Debug, Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
}

impl Progress {
    /// the share done, 0 to 1.
    pub fn fraction(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 {
            return 0.0;
        }
        (self.done.load(Ordering::Relaxed) as f64 / total as f64).clamp(0.0, 1.0) as f32
    }

    fn add(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// the bytes match their hash.
    Good,
    /// they do not, or are not all there.
    Bad,
    /// nothing to check, the part is absent or has no hash recorded.
    Unchecked,
}

/// one checked part of the title.
#[derive(Debug, Clone)]
pub struct Part {
    pub name: &'static str,
    pub status: Status,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub parts: Vec<Part>,
    /// RomFS files holding at least one damaged block, by path, the first
    /// MAX_LISTED_FILES of them.
    pub damaged_files: Vec<String>,
    /// how many files are damaged in all.
    pub damaged_file_count: usize,
    /// RomFS data blocks that do not match their hash.
    pub bad_blocks: u64,
    /// bytes of game data checked.
    pub checked_bytes: u64,
    /// the check was stopped before it finished.
    pub cancelled: bool,
    /// the ExeFS's hash as the NCCH header records it, which seals the code,
    /// banner and icon, when one is recorded.
    pub recorded_exefs: Option<[u8; 32]>,
    /// the RomFS's, which seals its whole hash tree and so all game data.
    /// the same for a release whatever the container, so it names one.
    pub recorded_romfs: Option<[u8; 32]>,
}

impl Report {
    /// any part does not match.
    pub fn is_damaged(&self) -> bool {
        self.parts.iter().any(|part| part.status == Status::Bad)
    }

    /// finished with every recorded hash matching and at least one checked.
    pub fn is_good(&self) -> bool {
        !self.cancelled && !self.is_damaged() && self.parts.iter().any(|part| part.status == Status::Good)
    }

    fn status(&self, name: &str) -> Option<Status> {
        self.parts.iter().find(|part| part.name == name).map(|part| part.status)
    }

    /// the ExeFS's recorded hash, when the ExeFS matched it: the code is
    /// then exactly what that hash stands for.
    pub fn vouched_exefs(&self) -> Option<[u8; 32]> {
        (!self.cancelled && self.status("ExeFS") == Some(Status::Good)).then_some(self.recorded_exefs).flatten()
    }

    /// the RomFS's recorded hash, when its tree and every data block
    /// matched: the game data is then exactly what that hash stands for.
    pub fn vouched_romfs(&self) -> Option<[u8; 32]> {
        let good = |name| self.status(name) == Some(Status::Good);
        (!self.cancelled && good("RomFS hash tree") && good("RomFS data")).then_some(self.recorded_romfs).flatten()
    }

    /// one line for the log and bug reports.
    pub fn summary(&self) -> String {
        if self.cancelled {
            return "ROM check: cancelled".to_owned();
        }
        if self.is_damaged() {
            let bad: Vec<String> = self
                .parts
                .iter()
                .filter(|part| part.status == Status::Bad)
                .map(|part| match &part.note {
                    Some(note) => format!("{} ({note})", part.name),
                    None => part.name.to_owned(),
                })
                .collect();
            let mut line = format!("ROM check: DAMAGED, {}", bad.join("; "));
            if self.damaged_file_count > 0 {
                let more = self.damaged_file_count.saturating_sub(self.damaged_files.len());
                line += &format!("; damaged files: {}", self.damaged_files.join(", "));
                if more > 0 {
                    line += &format!(" and {more} more");
                }
            }
            return line;
        }
        if !self.is_good() {
            return "ROM check: nothing to check, the ROM records no hashes".to_owned();
        }
        let unchecked: Vec<&str> =
            self.parts.iter().filter(|part| part.status == Status::Unchecked).map(|part| part.name).collect();
        let mut line = format!("ROM check: OK, {} MiB of game data match their hashes", self.checked_bytes >> 20);
        if !unchecked.is_empty() {
            line += &format!(" (no hashes for {})", unchecked.join(", "));
        }
        line
    }

    fn push(&mut self, name: &'static str, status: Status, note: Option<String>) {
        self.parts.push(Part { name, status, note });
    }
}

/// a hash of all zeros is none recorded.
fn recorded(hash: &[u8]) -> bool {
    hash.iter().any(|&b| b != 0)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// len bytes at offset, None when the image ends first.
fn read(image: &RomImage, offset: u64, len: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0; len];
    (image.read_at(offset, &mut buf) == len).then_some(buf)
}

/// one level of the IVFC tree, where its bytes lie in the RomFS and the
/// size of the blocks hashed into the level above.
#[derive(Debug, Clone, Copy)]
struct Level {
    offset: u64,
    size: u64,
    block: u64,
}

impl Level {
    fn blocks(&self) -> u64 {
        self.size.div_ceil(self.block)
    }
}

/// what the IVFC header says of the hash tree.
#[derive(Debug, Clone, Copy)]
enum Ivfc {
    /// it has none, no master hash, as a RomFS some tools build.
    Untreed,
    Unreadable,
    /// the master hash size and the three levels.
    Tree(u64, [Level; 3]),
}

/// the IVFC header's master hash size and its three levels, the bytes laid
/// out header and master hash, then level 3, then levels 1 and 2.
fn ivfc(header: Option<Vec<u8>>) -> Ivfc {
    let Some(header) = header else { return Ivfc::Unreadable };
    match ivfc_levels(&header) {
        Some((0, _)) => Ivfc::Untreed,
        Some((master, levels)) => Ivfc::Tree(master, levels),
        None if header.len() >= 0x0C && &header[..4] == b"IVFC" && header[0x08..0x0C] == [0; 4] => Ivfc::Untreed,
        None => Ivfc::Unreadable,
    }
}

fn ivfc_levels(header: &[u8]) -> Option<(u64, [Level; 3])> {
    let u32_at = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
    let u64_at = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().unwrap());
    if header.len() < 0x60 || &header[..4] != b"IVFC" || u32_at(0x04) != 0x0001_0000 {
        return None;
    }
    let master = u32_at(0x08) as u64;
    let mut sizes = [(0u64, 0u64); 3];
    for (i, size) in sizes.iter_mut().enumerate() {
        let at = 0x0C + i * 0x18;
        let log2 = u32_at(at + 0x10);
        if !(6..=20).contains(&log2) {
            return None;
        }
        *size = (u64_at(at + 0x08), 1u64 << log2);
    }
    let align = |n: u64, to: u64| n.next_multiple_of(to);
    let l3 = Level { offset: align(0x60 + master, sizes[2].1), size: sizes[2].0, block: sizes[2].1 };
    let l1 = Level { offset: align(l3.offset + l3.size, sizes[0].1), size: sizes[0].0, block: sizes[0].1 };
    let l2 = Level { offset: align(l1.offset + l1.size, sizes[1].1), size: sizes[1].0, block: sizes[1].1 };
    Some((master, [l1, l2, l3]))
}

/// the blocks of data, each zero-padded to block bytes, whose hashes are
/// not the ones in hashes, by index from first.
fn bad_blocks(data: &[u8], block: u64, hashes: &[u8], first: u64, bad: &mut Vec<u64>) {
    let mut padded = Vec::new();
    for (i, chunk) in data.chunks(block as usize).enumerate() {
        let index = first + i as u64;
        let digest = if chunk.len() as u64 == block {
            sha256(chunk)
        } else {
            padded.clear();
            padded.extend_from_slice(chunk);
            padded.resize(block as usize, 0);
            sha256(&padded)
        };
        let at = index as usize * 32;
        if hashes.get(at..at + 32) != Some(&digest[..]) {
            bad.push(index);
        }
    }
}

impl Title {
    /// checks the title's own image against its hashes, reporting progress
    /// and stopping when asked. an update attached is not checked, it is an
    /// image of its own.
    pub fn verify(&self, progress: &Progress) -> Report {
        let mut report = Report::default();
        let image = &*self.image;
        let ncch = self.ncch_offset;
        let Some(header) = read(image, ncch, 0x200) else {
            report.push("NCCH header", Status::Bad, Some("the file ends before it".into()));
            return report;
        };

        let seal = |range: std::ops::Range<usize>| -> Option<[u8; 32]> {
            let hash: [u8; 32] = header[range].try_into().ok()?;
            recorded(&hash).then_some(hash)
        };
        if self.ncch.exefs_size != 0 {
            report.recorded_exefs = seal(0x1C0..0x1E0);
        }
        if self.romfs.is_some() {
            report.recorded_romfs = seal(0x1E0..0x200);
        }

        let romfs = ncch + self.ncch.romfs_offset;
        let ivfc = ivfc(self.romfs.as_ref().and_then(|_| read(image, romfs, 0x60)));
        let exefs_files: u64 = self.exefs.entries.iter().map(|entry| entry.size).sum();
        let tree: u64 = match ivfc {
            Ivfc::Tree(_, [l1, l2, l3]) => l1.size + l2.size + l3.size,
            _ => 0,
        };
        progress.done.store(0, Ordering::Relaxed);
        progress.total.store(0x400 + self.ncch.exefs_hash_size + exefs_files + self.ncch.romfs_hash_size + tree, Ordering::Relaxed);

        // the exheader, its first 0x400 bytes
        let hash = &header[0x160..0x180];
        if self.ncch.exheader_size == 0 || !recorded(hash) {
            report.push("ExHeader", Status::Unchecked, None);
        } else {
            let ok = read(image, ncch + 0x200, 0x400).is_some_and(|data| sha256(&data) == hash);
            report.push("ExHeader", if ok { Status::Good } else { Status::Bad }, None);
        }
        progress.add(0x400);

        self.verify_exefs(image, &header, progress, &mut report);
        if progress.cancelled() {
            report.cancelled = true;
            return report;
        }

        match (&self.romfs, ivfc) {
            (None, _) => report.push("RomFS", Status::Unchecked, None),
            (Some(_), Ivfc::Untreed) => report.push("RomFS", Status::Unchecked, Some("it has no hash tree".into())),
            (Some(_), Ivfc::Unreadable) => {
                report.push("RomFS", Status::Bad, Some("its IVFC header is unreadable".into()))
            }
            (Some(fs), Ivfc::Tree(master, levels)) => {
                self.verify_romfs(image, &header, romfs, master, levels, fs, progress, &mut report)
            }
        }
        report
    }

    fn verify_exefs(&self, image: &RomImage, header: &[u8], progress: &Progress, report: &mut Report) {
        if self.ncch.exefs_size == 0 {
            report.push("ExeFS", Status::Unchecked, None);
            return;
        }
        let mut bad = Vec::new();
        let mut checked = false;
        let hash = &header[0x1C0..0x1E0];
        if recorded(hash) {
            checked = true;
            let size = self.ncch.exefs_hash_size as usize;
            if !read(image, self.exefs_offset, size).is_some_and(|data| sha256(&data) == hash) {
                bad.push("header".to_owned());
            }
        }
        progress.add(self.ncch.exefs_hash_size);
        for entry in &self.exefs.entries {
            if recorded(&entry.hash) {
                checked = true;
                let at = self.exefs_offset + crate::exefs::HEADER_SIZE + entry.offset;
                let ok = usize::try_from(entry.size)
                    .ok()
                    .and_then(|size| read(image, at, size))
                    .is_some_and(|data| sha256(&data) == entry.hash);
                if !ok {
                    bad.push(entry.name.clone());
                }
            }
            progress.add(entry.size);
        }
        let status = match (bad.is_empty(), checked) {
            (false, _) => Status::Bad,
            (true, true) => Status::Good,
            (true, false) => Status::Unchecked,
        };
        report.push("ExeFS", status, (!bad.is_empty()).then(|| bad.join(", ")));
    }

    #[allow(clippy::too_many_arguments)]
    fn verify_romfs(
        &self,
        image: &RomImage,
        header: &[u8],
        romfs: u64,
        master_size: u64,
        [l1, l2, l3]: [Level; 3],
        fs: &crate::RomFs,
        progress: &Progress,
        report: &mut Report,
    ) {
        // the IVFC header and master hash, under the NCCH's hash
        let hash = &header[0x1E0..0x200];
        let hash_size = self.ncch.romfs_hash_size;
        let superblock = if hash_size == 0 || !recorded(hash) {
            None
        } else {
            Some(read(image, romfs, hash_size as usize).is_some_and(|data| sha256(&data) == hash))
        };
        progress.add(hash_size);

        // levels 1 and 2, the hashes of the levels below them
        let master = read(image, romfs + 0x60, master_size as usize);
        let level1 = read(image, romfs + l1.offset, l1.size as usize);
        let level2 = read(image, romfs + l2.offset, l2.size as usize);
        let mut tree_bad = Vec::new();
        let complete = master.is_some() && level1.is_some() && level2.is_some();
        if let (Some(master), Some(level1), Some(level2)) = (&master, &level1, &level2) {
            bad_blocks(level1, l1.block, master, 0, &mut tree_bad);
            bad_blocks(level2, l2.block, level1, 0, &mut tree_bad);
        }
        progress.add(l1.size + l2.size);
        let status =
            if superblock == Some(false) || !complete || !tree_bad.is_empty() { Status::Bad } else { Status::Good };
        let note = if superblock == Some(false) {
            Some("its header does not match the NCCH's hash".to_owned())
        } else if !complete {
            Some("the file ends before it".to_owned())
        } else if !tree_bad.is_empty() {
            Some("its hash tree is damaged, so the data check may blame good blocks".to_owned())
        } else {
            None
        };
        report.push("RomFS hash tree", status, note);

        // level 3, the game's data, against level 2
        let start = romfs + l3.offset;
        let blocks = l3.blocks();
        let Some(hashes) = level2 else {
            // levels 1 and 2 come after the data, so a file cut short loses
            // them first. what it still holds cannot be checked, what lies
            // past its end is missing.
            let len = image.len() as u64;
            let reached = len.saturating_sub(start).min(l3.size);
            let missing = l3.size - reached;
            progress.add(l3.size);
            if missing == 0 {
                report.push("RomFS data", Status::Unchecked, Some("its hashes are missing".into()));
                return;
            }
            let bad: Vec<u64> = ((reached / l3.block)..blocks).collect();
            report.bad_blocks = bad.len() as u64;
            report.push(
                "RomFS data",
                Status::Bad,
                Some(format!("the file is cut short, {} MiB of game data missing", missing.div_ceil(1 << 20))),
            );
            let (files, count) = damaged_files(fs, start, l3.block, &bad);
            report.damaged_files = files;
            report.damaged_file_count = count;
            return;
        };
        let per_read = (1u64 << 20).div_ceil(l3.block).max(1);
        let mut bad = Vec::new();
        let mut buf = vec![0u8; (per_read * l3.block) as usize];
        let mut short = false;
        let mut index = 0;
        while index < blocks {
            if progress.cancelled() {
                report.cancelled = true;
                return;
            }
            let count = per_read.min(blocks - index);
            let len = ((count * l3.block).min(l3.size - index * l3.block)) as usize;
            let got = image.read_at(start + index * l3.block, &mut buf[..len]);
            if got < len {
                // the file ends here: the whole blocks it reached are
                // checked, the rest of the level is damaged
                short = true;
                let whole = got as u64 / l3.block;
                bad_blocks(&buf[..(whole * l3.block) as usize], l3.block, &hashes, index, &mut bad);
                bad.extend((index + whole)..blocks);
                progress.add(l3.size - index * l3.block);
                break;
            }
            bad_blocks(&buf[..len], l3.block, &hashes, index, &mut bad);
            progress.add(len as u64);
            index += count;
        }
        report.checked_bytes = l3.size;
        report.bad_blocks = bad.len() as u64;
        if bad.is_empty() {
            report.push("RomFS data", Status::Good, None);
            return;
        }
        let note = format!(
            "{} of {blocks} blocks do not match{}",
            bad.len(),
            if short { ", the file ends early" } else { "" }
        );
        report.push("RomFS data", Status::Bad, Some(note));
        let (files, count) = damaged_files(fs, start, l3.block, &bad);
        report.damaged_files = files;
        report.damaged_file_count = count;
    }
}

/// the paths of the files in fs that overlap a bad block of level 3, which
/// starts at start, the first MAX_LISTED_FILES of them sorted, and how many
/// there are. damage in front of the file data is in the directory tables.
fn damaged_files(fs: &crate::RomFs, start: u64, block: u64, bad: &[u64]) -> (Vec<String>, usize) {
    let mut found = Vec::new();
    let tables_end = fs.base + fs.header.file_data_offset as u64;
    if bad.first().is_some_and(|&first| start + first * block < tables_end) {
        found.push("(RomFS directory tables)".to_owned());
    }
    let mut stack = match fs.root() {
        Ok(root) => vec![(String::new(), root)],
        Err(_) => Vec::new(),
    };
    let mut visited = 0usize;
    while let Some((path, dir)) = stack.pop() {
        visited += 1;
        if visited > 1 << 20 {
            break;
        }
        for (_, file) in fs.files(&dir) {
            if file.data_size == 0 {
                continue;
            }
            let at = fs.file_data_offset(&file).saturating_sub(start);
            let first = at / block;
            let last = (at + file.data_size - 1) / block;
            let hit = match bad.binary_search(&first) {
                Ok(_) => true,
                Err(i) => bad.get(i).is_some_and(|&b| b <= last),
            };
            if hit {
                found.push(join(&path, &file.name));
            }
        }
        for (_, sub) in fs.subdirs(&dir) {
            stack.push((join(&path, &sub.name), sub));
        }
    }
    found.sort();
    let count = found.len();
    found.truncate(MAX_LISTED_FILES);
    (found, count)
}

fn join(path: &str, name: &str) -> String {
    match (path.is_empty(), name.is_empty()) {
        (_, true) => path.to_owned(),
        (true, false) => name.to_owned(),
        (false, false) => format!("{path}/{name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{hashed_ncch, ncch, write};

    const PROGRAM: u64 = 0x0004_0000_0003_0100;

    fn files() -> Vec<(&'static str, Vec<u8>)> {
        let noise = |seed: u32, len: usize| -> Vec<u8> {
            let mut x = seed;
            (0..len)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect()
        };
        vec![
            ("sound/stream/voice_ch04.bcstm", noise(1, 40_000)),
            ("sound/stream/voice_ch05.bcstm", noise(2, 30_000)),
            ("stage/ch04.bin", noise(3, 9_000)),
        ]
    }

    fn check(test: &str, data: &[u8]) -> Report {
        let path = write("verify", test, data);
        let title = Title::load(&path).unwrap();
        let report = title.verify(&Progress::default());
        let _ = std::fs::remove_file(path);
        report
    }

    fn status(report: &Report, name: &str) -> Status {
        report.parts.iter().find(|part| part.name == name).unwrap().status
    }

    fn file_data_at(data: &[u8], name: &str) -> usize {
        let path = write("verify", &format!("find-{}", name.replace('/', "_")), data);
        let title = Title::load(&path).unwrap();
        let fs = title.romfs.as_ref().unwrap();
        let at = fs.file_data_offset(&fs.lookup(name).unwrap()) as usize;
        let _ = std::fs::remove_file(path);
        at
    }

    #[test]
    fn a_good_rom_matches_all_its_hashes() {
        let files = files();
        let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, d)| (*p, d.as_slice())).collect();
        let data = hashed_ncch(PROGRAM, &[0xAB; 3000], &refs);
        let progress = Progress::default();
        let path = write("verify", "good", &data);
        let report = Title::load(&path).unwrap().verify(&progress);
        let _ = std::fs::remove_file(path);
        assert!(report.is_good(), "{report:?}");
        assert_eq!(progress.fraction(), 1.0);
        for name in ["ExHeader", "ExeFS", "RomFS hash tree", "RomFS data"] {
            assert_eq!(status(&report, name), Status::Good, "{name}");
        }
        assert!(report.summary().starts_with("ROM check: OK"), "{}", report.summary());
        let header = &data[0x100..0x200];
        assert_eq!(report.vouched_exefs().map(|h| h.to_vec()), Some(header[0xC0..0xE0].to_vec()));
        assert_eq!(report.vouched_romfs().map(|h| h.to_vec()), Some(header[0xE0..0x100].to_vec()));
    }

    #[test]
    fn damage_in_a_file_names_that_file() {
        let files = files();
        let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, d)| (*p, d.as_slice())).collect();
        let mut data = hashed_ncch(PROGRAM, &[0xAB; 3000], &refs);
        let at = file_data_at(&data, "sound/stream/voice_ch04.bcstm") + 20_000;
        data[at] ^= 0x40;
        let report = check("damaged-file", &data);
        assert!(report.is_damaged());
        assert_eq!(status(&report, "RomFS data"), Status::Bad);
        assert_eq!(status(&report, "RomFS hash tree"), Status::Good);
        assert_eq!(status(&report, "ExeFS"), Status::Good);
        assert_eq!(report.bad_blocks, 1);
        assert_eq!(report.damaged_files, ["sound/stream/voice_ch04.bcstm"]);
        assert!(report.summary().contains("voice_ch04"), "{}", report.summary());
        // damaged data vouches for nothing of its own, the code still does
        assert!(report.recorded_romfs.is_some() && report.vouched_romfs().is_none());
        assert!(report.vouched_exefs().is_some());
    }

    #[test]
    fn damaged_code_is_found_in_the_exefs() {
        let files = files();
        let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, d)| (*p, d.as_slice())).collect();
        let mut data = hashed_ncch(PROGRAM, &[0xAB; 3000], &refs);
        data[0x800 + 100] ^= 1; // inside .code, after the ExeFS header at 0x600
        let report = check("damaged-code", &data);
        assert_eq!(status(&report, "ExeFS"), Status::Bad);
        assert_eq!(report.parts.iter().find(|p| p.name == "ExeFS").unwrap().note.as_deref(), Some(".code"));
        assert_eq!(status(&report, "RomFS data"), Status::Good);
    }

    #[test]
    fn a_rom_cut_short_is_damaged_to_its_end() {
        let files = files();
        let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, d)| (*p, d.as_slice())).collect();
        let data = hashed_ncch(PROGRAM, &[0xAB; 3000], &refs);
        let cut = file_data_at(&data, "sound/stream/voice_ch05.bcstm") + 5000;
        let report = check("truncated", &data[..cut]);
        assert_eq!(status(&report, "RomFS data"), Status::Bad);
        assert!(report.damaged_files.iter().any(|f| f.ends_with("voice_ch05.bcstm")), "{report:?}");
        assert!(report.damaged_files.iter().any(|f| f.ends_with("ch04.bin")), "{report:?}");
        assert!(!report.damaged_files.iter().any(|f| f.ends_with("voice_ch04.bcstm")), "{report:?}");
    }

    /// a CIA checks against the hashes of the NCCH inside it.
    #[test]
    fn a_cia_is_verified_through_its_content() {
        let files = files();
        let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, d)| (*p, d.as_slice())).collect();
        let ncch = hashed_ncch(PROGRAM, &[0xAB; 3000], &refs);
        let cia = crate::testing::cia(PROGRAM, 0, &[(0, Some(&ncch))]);
        let report = check("cia-good", &cia);
        assert!(report.is_good(), "{report:?}");

        let mut damaged = cia.clone();
        let at = cia.len() - ncch.len() + file_data_at(&ncch, "stage/ch04.bin") + 100;
        damaged[at] ^= 1;
        let report = check("cia-damaged", &damaged);
        // one block, which may hold the end of the file before it too
        assert_eq!(report.bad_blocks, 1);
        assert!(report.damaged_files.iter().any(|f| f == "stage/ch04.bin"), "{report:?}");
    }

    #[test]
    fn a_rom_without_hashes_is_not_called_damaged() {
        let report = check("unhashed", &ncch(PROGRAM, Some(&[1; 64]), &[("a.bin", b"data")]));
        assert!(!report.is_damaged(), "{report:?}");
        assert!(!report.is_good());
    }

    #[test]
    fn a_check_can_be_stopped() {
        let files = files();
        let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, d)| (*p, d.as_slice())).collect();
        let path = write("verify", "cancel", &hashed_ncch(PROGRAM, &[0xAB; 3000], &refs));
        let progress = Progress::default();
        progress.cancel.store(true, Ordering::Relaxed);
        let report = Title::load(&path).unwrap().verify(&progress);
        let _ = std::fs::remove_file(path);
        assert!(report.cancelled && !report.is_good());
    }

    /// on a real dump when ZAKURO_VERIFY_ROM names one, which takes the
    /// seconds hashing a whole game does.
    #[test]
    #[ignore]
    fn a_real_rom_checks_out() {
        let Ok(path) = std::env::var("ZAKURO_VERIFY_ROM") else { return };
        let started = std::time::Instant::now();
        let report = Title::load(&path).unwrap().verify(&Progress::default());
        println!("{} in {:.1} s", report.summary(), started.elapsed().as_secs_f64());
        println!("{report:#?}");
    }
}
