//! small NCCH and CIA files for tests, of the shape the console's have,
//! for the crates that read them.

use crate::romfs_build::{self, BuildFile};

fn put(out: &mut [u8], at: usize, bytes: &[u8]) {
    out[at..at + bytes.len()].copy_from_slice(bytes);
}

/// a decrypted NCCH of program_id, its code all text in one page when it
/// has code, and a RomFS of files, the way DLC has only a RomFS.
pub fn ncch(program_id: u64, code: Option<&[u8]>, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = vec![0; 0x800];
    put(&mut out, 0x100, b"NCCH");
    put(&mut out, 0x118, &program_id.to_le_bytes());
    out[0x18F] = 0x04;
    if let Some(code) = code {
        // the exheader after the header, the ExeFS at 0x600 with .code its
        // only file
        put(&mut out, 0x1A0, &3u32.to_le_bytes());
        put(&mut out, 0x210, &[0x0010_0000, 1, code.len() as u32].map(u32::to_le_bytes).concat());
        put(&mut out, 0x600, b".code");
        put(&mut out, 0x60C, &(code.len() as u32).to_le_bytes());
        out.extend_from_slice(code);
    }
    // the RomFS, an IVFC header without hashes and level 3 right after
    let files: Vec<_> = files.iter().map(|(path, data)| BuildFile { path: path.to_string(), data: data.to_vec() }).collect();
    let at = out.len().next_multiple_of(0x200);
    out.resize(at + 0x60, 0);
    put(&mut out, at, b"IVFC");
    put(&mut out, at + 0x04, &0x0001_0000u32.to_le_bytes());
    out[at + 0x4C] = 4;
    out.extend(romfs_build::build(&files));
    let size = (out.len() - at).div_ceil(0x200);
    out.resize(at + size * 0x200, 0);
    put(&mut out, 0x1B0, &((at / 0x200) as u32).to_le_bytes());
    put(&mut out, 0x1B4, &(size as u32).to_le_bytes());
    out
}

/// a decrypted executable NCCH of program_id with every hash a dump has
/// filled in: the exheader's, the ExeFS's and its .code's, and the RomFS's
/// IVFC tree of 4 KiB blocks over files, laid out as the console's are.
pub fn hashed_ncch(program_id: u64, code: &[u8], files: &[(&str, &[u8])]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let sha = |data: &[u8]| -> [u8; 32] { Sha256::digest(data).into() };
    const BLOCK: usize = 0x1000;
    let hash_blocks = |data: &[u8]| -> Vec<u8> {
        data.chunks(BLOCK)
            .flat_map(|chunk| {
                let mut block = chunk.to_vec();
                block.resize(BLOCK, 0);
                sha(&block)
            })
            .collect()
    };

    let mut out = vec![0; 0x600];
    put(&mut out, 0x100, b"NCCH");
    put(&mut out, 0x118, &program_id.to_le_bytes());
    put(&mut out, 0x180, &0x400u32.to_le_bytes());
    out[0x18D] = 0x02;
    out[0x18F] = 0x04;
    put(&mut out, 0x210, &[0x0010_0000, 1, code.len() as u32].map(u32::to_le_bytes).concat());
    let exheader = sha(&out[0x200..0x600]);
    put(&mut out, 0x160, &exheader);

    // the ExeFS at 0x600, .code its only file
    let mut exefs = vec![0; 0x200];
    put(&mut exefs, 0, b".code");
    put(&mut exefs, 0x0C, &(code.len() as u32).to_le_bytes());
    put(&mut exefs, 0x1E0, &sha(code));
    let exefs_hash = sha(&exefs);
    exefs.extend_from_slice(code);
    exefs.resize(exefs.len().next_multiple_of(0x200), 0);
    put(&mut out, 0x1A0, &3u32.to_le_bytes());
    put(&mut out, 0x1A4, &((exefs.len() / 0x200) as u32).to_le_bytes());
    put(&mut out, 0x1A8, &1u32.to_le_bytes());
    put(&mut out, 0x1C0, &exefs_hash);
    out.extend(exefs);

    // the RomFS: header and master hash, level 3, then levels 1 and 2
    let files: Vec<_> = files.iter().map(|(path, data)| BuildFile { path: path.to_string(), data: data.to_vec() }).collect();
    let level3 = romfs_build::build(&files);
    let level2 = hash_blocks(&level3);
    let level1 = hash_blocks(&level2);
    let master = hash_blocks(&level1);
    let mut romfs = vec![0; 0x60];
    put(&mut romfs, 0, b"IVFC");
    put(&mut romfs, 0x04, &0x0001_0000u32.to_le_bytes());
    put(&mut romfs, 0x08, &(master.len() as u32).to_le_bytes());
    let mut logical = 0u64;
    for (i, size) in [level1.len(), level2.len(), level3.len()].into_iter().enumerate() {
        let at = 0x0C + i * 0x18;
        put(&mut romfs, at, &logical.to_le_bytes());
        put(&mut romfs, at + 0x08, &(size as u64).to_le_bytes());
        put(&mut romfs, at + 0x10, &12u32.to_le_bytes());
        logical = (logical + size as u64).next_multiple_of(BLOCK as u64);
    }
    put(&mut romfs, 0x54, &0x5Cu32.to_le_bytes());
    romfs.extend_from_slice(&master);
    let hash_size = romfs.len().next_multiple_of(0x200);
    for level in [&level3, &level1, &level2] {
        romfs.resize(romfs.len().next_multiple_of(BLOCK), 0);
        romfs.extend_from_slice(level);
    }
    romfs.resize(romfs.len().next_multiple_of(0x200), 0);
    let superblock = {
        let mut head = romfs[..hash_size.min(romfs.len())].to_vec();
        head.resize(hash_size, 0);
        sha(&head)
    };

    let at = out.len().next_multiple_of(0x200);
    out.resize(at, 0);
    put(&mut out, 0x1B0, &((at / 0x200) as u32).to_le_bytes());
    put(&mut out, 0x1B4, &((romfs.len() / 0x200) as u32).to_le_bytes());
    put(&mut out, 0x1B8, &((hash_size / 0x200) as u32).to_le_bytes());
    put(&mut out, 0x1E0, &superblock);
    out.extend(romfs);
    let units = (out.len() / 0x200) as u32;
    put(&mut out, 0x104, &units.to_le_bytes());
    out
}

/// a CIA of title_id at version, without certificates or a ticket, with a
/// content record for each of contents, by index, and the bytes of those
/// given.
pub fn cia(title_id: u64, version: u16, contents: &[(u16, Option<&[u8]>)]) -> Vec<u8> {
    // the TMD's signature, then its header, with the records 0x9C4 into it
    let header = 0x2040 + 0x140;
    let tmd_size = 0x140 + 0x9C4 + contents.len() * 0x30;
    let mut out = vec![0; 0x2040 + tmd_size];
    put(&mut out, 0, &0x2020u32.to_le_bytes());
    put(&mut out, 0x10, &(tmd_size as u32).to_le_bytes());
    put(&mut out, 0x2040, &0x0001_0004u32.to_be_bytes());
    put(&mut out, header + 0x4C, &title_id.to_be_bytes());
    put(&mut out, header + 0x9C, &version.to_be_bytes());
    put(&mut out, header + 0x9E, &(contents.len() as u16).to_be_bytes());
    for (i, &(index, data)) in contents.iter().enumerate() {
        let record = header + 0x9C4 + i * 0x30;
        put(&mut out, record, &(0x100 + index as u32).to_be_bytes());
        put(&mut out, record + 0x04, &index.to_be_bytes());
        put(&mut out, record + 0x08, &(data.map_or(0x200, <[u8]>::len) as u64).to_be_bytes());
        if data.is_some() {
            out[0x20 + index as usize / 8] |= 0x80 >> (index % 8);
        }
    }
    for data in contents.iter().filter_map(|&(_, data)| data) {
        out.resize(out.len().next_multiple_of(0x40), 0);
        out.extend_from_slice(data);
    }
    out
}

/// writes data to a file in the temporary folder named for test.
pub fn write(test: &str, name: &str, data: &[u8]) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("zakuro-{}-{test}-{name}", std::process::id()));
    std::fs::write(&path, data).unwrap();
    path
}
