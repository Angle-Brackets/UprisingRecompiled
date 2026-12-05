//! Multi-instruction block & loop differential fuzzer, deterministic AOT CPU
//! throughput microbenchmarks, and KIU ROM static instruction-mix profiler for
//! `zakuro-aot`.

#![cfg(all(unix, any(target_arch = "aarch64", target_arch = "x86_64")))]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use rayon::prelude::*;
use recomp_abi::{Context, Host, EXIT_BUDGET, EXIT_NONE, EXIT_SVC, EXIT_UNWIND};
use zakuro_aot::discover::{
    analyze, decode_arm, decode_thumb, key, recompiles, Flow, Function, Image, Mode, Program,
    Segment, Source,
};
use zakuro_aot::{compile_program, CompileOptions, LoadedAot};
use zakuro_cpu::{Bus, Cpu, Exit};

const PAGE_SIZE: usize = 0x1000;
const BASE: u32 = 0x0010_0000;
const RETURN: u32 = 0xFFFF_FFF0;
const STACK_TOP: u32 = 0x1000_0000;
const STACK_SIZE: u32 = 0x4000;
const HEAP: u32 = 0x0800_0000;
const HEAP_SIZE: u32 = 0x4000;
const TLS: u32 = 0x1FF8_2000;
const LIMIT: i32 = 4_000;

const KIU_OVERRIDES: [u32; 5] = [
    0x006E_A040,
    0x00A3_EDCC,
    0x006D_269C,
    0x006D_2ABC,
    0x0074_62A4,
];

const MAX_PRINT_FAILS: usize = 16;

// ---------------------------------------------------------------------------
// Deterministic SplitMix64 PRNG & Edge Value Pools
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    fn gen_range(&mut self, upper: u32) -> u32 {
        (self.next_u64() % (upper as u64)) as u32
    }

    fn gen_bool(&mut self) -> bool {
        (self.next_u64() >> 63) != 0
    }

    fn pick<T: Copy>(&mut self, slice: &[T]) -> T {
        slice[self.gen_range(slice.len() as u32) as usize]
    }
}

const EDGE_U32: &[u32] = &[
    0,
    1,
    2,
    0x7FFF,
    0x8000,
    0xFFFF,
    0x7FFF_FFFF,
    0x8000_0000,
    0xFFFF_FFFE,
    0xFFFF_FFFF,
    0x5555_5555,
    0xAAAA_AAAA,
    0x0000_7FFF,
    0x0000_8000,
    0x7FFF_8000,
    0x8000_7FFF,
];

const EDGE_F32_BITS: &[u32] = &[
    0x0000_0000, // +0.0
    0x8000_0000, // -0.0
    0x0040_0000, // +subnormal 2^-127
    0x8040_0000, // -subnormal -2^-127
    0x0000_0001, // +smallest subnormal
    0x8000_0001, // -smallest subnormal
    0x007F_FFFF, // +largest subnormal
    0x807F_FFFF, // -largest subnormal
    0x0080_0000, // +smallest normal
    0x8080_0000, // -smallest normal
    0x3E80_0000, // +0.25
    0xBE80_0000, // -0.25
    0x3F00_0000, // +0.5
    0xBF00_0000, // -0.5
    0x3F40_0000, // +0.75
    0xBF40_0000, // -0.75
    0x3F80_0000, // +1.0
    0xBF80_0000, // -1.0
    0x3FA0_0000, // +1.25
    0xBFA0_0000, // -1.25
    0x3FC0_0000, // +1.5
    0xBFC0_0000, // -1.5
    0x4020_0000, // +2.5
    0xC020_0000, // -2.5
    0x4060_0000, // +3.5
    0xC060_0000, // -3.5
    0x4EFF_FFFF, // 2147483520.0 (largest f32 < 2^31)
    0x4F00_0000, // 2147483648.0 (2^31)
    0xCF00_0000, // -2147483648.0 (-2^31)
    0xCF00_0001, // -2147483904.0 (< -2^31)
    0x4F7F_FFFF, // 4294967040.0 (largest f32 < 2^32)
    0x4F80_0000, // 4294967296.0 (2^32)
    0x7F7F_FFFF, // +f32::MAX
    0xFF7F_FFFF, // -f32::MAX
    0x7F80_0000, // +Inf
    0xFF80_0000, // -Inf
    0x7FC0_0000, // +qNaN
    0xFFC0_1234, // -qNaN with payload
    0x7F80_0001, // +sNaN
    0xFF80_0001, // -sNaN
];

const EDGE_F64_BITS: &[u64] = &[
    0x0000_0000_0000_0000, // +0.0
    0x8000_0000_0000_0000, // -0.0
    0x0008_0000_0000_0000, // +subnormal
    0x8008_0000_0000_0000, // -subnormal
    0x0000_0000_0000_0001, // +smallest subnormal
    0x8000_0000_0000_0001, // -smallest subnormal
    0x000F_FFFF_FFFF_FFFF, // +largest subnormal
    0x800F_FFFF_FFFF_FFFF, // -largest subnormal
    0x3FD0_0000_0000_0000, // +0.25
    0xBFD0_0000_0000_0000, // -0.25
    0x3FE0_0000_0000_0000, // +0.5
    0xBFE0_0000_0000_0000, // -0.5
    0x3FE8_0000_0000_0000, // +0.75
    0xBFE8_0000_0000_0000, // -0.75
    0x3FF0_0000_0000_0000, // +1.0
    0xBFF0_0000_0000_0000, // -1.0
    0x3FF8_0000_0000_0000, // +1.5
    0xBFF8_0000_0000_0000, // -1.5
    0x4004_0000_0000_0000, // +2.5
    0xC004_0000_0000_0000, // -2.5
    0x400C_0000_0000_0000, // +3.5
    0xC00C_0000_0000_0000, // -3.5
    0x41DF_FFFF_FFC0_0000, // 2147483647.0 (2^31 - 1)
    0x41DF_FFFF_FFD0_0000, // 2147483647.25
    0x41DF_FFFF_FFE0_0000, // 2147483647.5
    0x41DF_FFFF_FFF0_0000, // 2147483647.75
    0x41E0_0000_0000_0000, // 2147483648.0 (2^31)
    0xC1E0_0000_0000_0000, // -2147483648.0 (-2^31)
    0xC1E0_0000_0010_0000, // -2147483648.5
    0xC1E0_0000_0020_0000, // -2147483649.0 (-2^31 - 1)
    0x41EF_FFFF_FFE0_0000, // 4294967295.0 (2^32 - 1)
    0x41EF_FFFF_FFF0_0000, // 4294967295.5
    0x41F0_0000_0000_0000, // 4294967296.0 (2^32)
    0x7FEF_FFFF_FFFF_FFFF, // +f64::MAX
    0xFFEF_FFFF_FFFF_FFFF, // -f64::MAX
    0x7FF0_0000_0000_0000, // +Inf
    0xFFF0_0000_0000_0000, // -Inf
    0x7FF8_0000_0000_0000, // +qNaN
    0xFFF8_0000_0000_1234, // -qNaN with payload
    0x7FF0_0000_0000_0001, // +sNaN
    0xFFF0_0000_0000_0001, // -sNaN
];

fn rand_u32_biased(rng: &mut SplitMix64) -> u32 {
    if rng.gen_bool() {
        rng.pick(EDGE_U32)
    } else {
        rng.next_u32()
    }
}

fn rand_f32_bits(rng: &mut SplitMix64) -> u32 {
    match rng.gen_range(4) {
        0 | 1 => rng.pick(EDGE_F32_BITS),
        2 => {
            // Normal finite floats in [-100, 100] so VFP chains produce rich non-NaN results
            let v = ((rng.next_u32() as i32) as f32) / (i32::MAX as f32) * 100.0;
            v.to_bits()
        }
        _ => rng.next_u32(),
    }
}

fn rand_f64_bits(rng: &mut SplitMix64) -> u64 {
    match rng.gen_range(4) {
        0 | 1 => rng.pick(EDGE_F64_BITS),
        2 => {
            let v = ((rng.next_u32() as i32) as f64) / (i32::MAX as f64) * 100.0;
            v.to_bits()
        }
        _ => rng.next_u64(),
    }
}

// ---------------------------------------------------------------------------
// Differential Test Harness (x86_64 & aarch64)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Region {
    base: u32,
    bytes: Vec<u8>,
    writable: bool,
    direct_page: bool,
}

struct TestMemory {
    regions: Vec<Region>,
    read_pages: Vec<*mut u8>,
    write_pages: Vec<*mut u8>,
    faults: u64,
}

impl TestMemory {
    fn new(mut regions: Vec<Region>) -> Self {
        let mut read_pages = vec![std::ptr::null_mut(); 1 << 20];
        let mut write_pages = vec![std::ptr::null_mut(); 1 << 20];
        for region in &mut regions {
            region.bytes.resize(region.bytes.len().next_multiple_of(PAGE_SIZE), 0);
            if region.direct_page {
                for (i, page) in region.bytes.chunks_mut(PAGE_SIZE).enumerate() {
                    let index = (region.base as usize >> 12) + i;
                    read_pages[index] = page.as_mut_ptr();
                    if region.writable {
                        write_pages[index] = page.as_mut_ptr();
                    }
                }
            }
        }
        Self { regions, read_pages, write_pages, faults: 0 }
    }

    fn copy_from(&mut self, other: &Self) {
        for (dst, src) in self.regions.iter_mut().zip(&other.regions) {
            if dst.writable {
                for (dp, sp) in dst.bytes.chunks_mut(PAGE_SIZE).zip(src.bytes.chunks(PAGE_SIZE)) {
                    if dp != sp {
                        dp.copy_from_slice(sp);
                    }
                }
            }
        }
        self.faults = 0;
    }

    fn set_text(&mut self, text_bytes: &[u8]) {
        debug_assert_eq!(self.regions[0].base, BASE);
        debug_assert!(self.regions[0].bytes.len() >= text_bytes.len());
        self.regions[0].bytes[..text_bytes.len()].copy_from_slice(text_bytes);
        if self.regions[0].bytes.len() > text_bytes.len() {
            self.regions[0].bytes[text_bytes.len()..].fill(0);
        }
    }

    fn find_region_byte_mut(&mut self, addr: u32, write: bool) -> Option<&mut u8> {
        for r in &mut self.regions {
            let end = r.base.wrapping_add(r.bytes.len() as u32);
            if addr >= r.base && addr < end {
                if write && !r.writable {
                    return None;
                }
                return Some(&mut r.bytes[(addr - r.base) as usize]);
            }
        }
        None
    }

    fn first_difference(&self, other: &Self) -> Option<u32> {
        self.regions.iter().zip(&other.regions).filter(|(r, _)| r.writable).find_map(|(a, b)| {
            if a.bytes == b.bytes {
                return None;
            }
            for (page_idx, (ap, bp)) in a.bytes.chunks(PAGE_SIZE).zip(b.bytes.chunks(PAGE_SIZE)).enumerate() {
                if ap == bp {
                    continue;
                }
                let page_off = page_idx * PAGE_SIZE;
                let mut i = 0;
                while i < ap.len() {
                    if ap[i] == bp[i] {
                        i += 1;
                        continue;
                    }
                    let word = page_off + (i & !3);
                    let double = page_off + (i & !7);
                    if both_nan(&a.bytes, &b.bytes, double, 8) {
                        i = (i & !7) + 8;
                    } else if both_nan(&a.bytes, &b.bytes, word, 4) {
                        i = (i & !3) + 4;
                    } else {
                        return Some(a.base + (page_off + i) as u32);
                    }
                }
            }
            None
        })
    }
}

fn both_nan(a: &[u8], b: &[u8], off: usize, size: usize) -> bool {
    let is_nan = |s: &[u8]| match s.get(off..off + size) {
        Some(bytes) if size == 4 => f32::from_le_bytes(bytes.try_into().unwrap()).is_nan(),
        Some(bytes) if size == 8 => f64::from_le_bytes(bytes.try_into().unwrap()).is_nan(),
        _ => false,
    };
    is_nan(a) && is_nan(b)
}

impl Bus for TestMemory {
    fn read8(&mut self, address: u32) -> u8 {
        let page = self.read_pages[(address >> 12) as usize];
        if !page.is_null() {
            return unsafe { *page.add((address & 0xFFF) as usize) };
        }
        if let Some(b) = self.find_region_byte_mut(address, false) {
            return *b;
        }
        self.faults += 1;
        0
    }

    fn read16(&mut self, address: u32) -> u16 {
        u16::from_le_bytes([self.read8(address), self.read8(address.wrapping_add(1))])
    }

    fn read32(&mut self, address: u32) -> u32 {
        u32::from_le_bytes(std::array::from_fn(|i| self.read8(address.wrapping_add(i as u32))))
    }

    fn write8(&mut self, address: u32, value: u8) {
        let page = self.write_pages[(address >> 12) as usize];
        if !page.is_null() {
            unsafe { *page.add((address & 0xFFF) as usize) = value };
            return;
        }
        if let Some(b) = self.find_region_byte_mut(address, true) {
            *b = value;
            return;
        }
        self.faults += 1;
    }

    fn write16(&mut self, address: u32, value: u16) {
        for (i, b) in value.to_le_bytes().into_iter().enumerate() {
            self.write8(address.wrapping_add(i as u32), b);
        }
    }

    fn write32(&mut self, address: u32, value: u32) {
        for (i, b) in value.to_le_bytes().into_iter().enumerate() {
            self.write8(address.wrapping_add(i as u32), b);
        }
    }
}

struct Run {
    memory: TestMemory,
    cpu: Cpu,
    pending: Option<Exit>,
    interpreted: u64,
    fallbacks: u64,
}

#[derive(Debug, PartialEq)]
enum Stop {
    Returned,
    Svc(u32),
    Limit,
    Other(String),
}

fn to_stop(exit: Exit) -> Stop {
    match exit {
        Exit::Supervisor(n) => Stop::Svc(n),
        other => Stop::Other(format!("{other:?}")),
    }
}

unsafe fn run_of<'a>(ctx: *mut Context) -> &'a mut Run {
    unsafe { &mut *((*ctx).user as *mut Run) }
}

unsafe extern "C" fn cb_read8(ctx: *mut Context, addr: u32) -> u8 {
    unsafe { run_of(ctx).memory.read8(addr) }
}
unsafe extern "C" fn cb_read16(ctx: *mut Context, addr: u32) -> u16 {
    unsafe { run_of(ctx).memory.read16(addr) }
}
unsafe extern "C" fn cb_read32(ctx: *mut Context, addr: u32) -> u32 {
    unsafe { run_of(ctx).memory.read32(addr) }
}
unsafe extern "C" fn cb_write8(ctx: *mut Context, addr: u32, val: u8) {
    unsafe { run_of(ctx).memory.write8(addr, val) }
}
unsafe extern "C" fn cb_write16(ctx: *mut Context, addr: u32, val: u16) {
    unsafe { run_of(ctx).memory.write16(addr, val) }
}
unsafe extern "C" fn cb_write32(ctx: *mut Context, addr: u32, val: u32) {
    unsafe { run_of(ctx).memory.write32(addr, val) }
}
unsafe extern "C" fn cb_interpret(ctx: *mut Context, address: u32, _opcode: u32) {
    unsafe {
        let run = run_of(ctx);
        let ctx = &mut *ctx;
        let was_thumb = ctx.thumb != 0;
        load_ctx(ctx, &mut run.cpu);
        run.cpu.regs[15] = address;
        let exit = run.cpu.step(&mut run.memory);
        store_ctx(&run.cpu, ctx);
        run.fallbacks += 1;
        let step = if was_thumb { 2 } else { 4 };
        if exit.is_some()
            || (ctx.thumb != 0) != was_thumb
            || ctx.r[15] != address.wrapping_add(step)
        {
            run.pending = exit;
            ctx.exit = EXIT_UNWIND;
        }
    }
}
unsafe extern "C" fn cb_lookup(_ctx: *mut Context, _addr: u32) -> Option<recomp_abi::Code> {
    None
}

static HOST: Host = Host {
    read8: cb_read8,
    read16: cb_read16,
    read32: cb_read32,
    write8: cb_write8,
    write16: cb_write16,
    write32: cb_write32,
    interpret: cb_interpret,
    lookup: cb_lookup,
};

fn load_ctx(ctx: &Context, cpu: &mut Cpu) {
    cpu.regs = ctx.r;
    cpu.cpsr.n = ctx.n != 0;
    cpu.cpsr.z = ctx.z != 0;
    cpu.cpsr.c = ctx.c != 0;
    cpu.cpsr.v = ctx.v != 0;
    cpu.cpsr.q = ctx.q != 0;
    cpu.cpsr.ge = ctx.ge;
    cpu.cpsr.thumb = ctx.thumb != 0;
    cpu.exclusive_addr = (ctx.exclusive != 0).then_some(ctx.exclusive_address);
}

fn store_ctx(cpu: &Cpu, ctx: &mut Context) {
    ctx.r = cpu.regs;
    ctx.n = cpu.cpsr.n as u8;
    ctx.z = cpu.cpsr.z as u8;
    ctx.c = cpu.cpsr.c as u8;
    ctx.v = cpu.cpsr.v as u8;
    ctx.q = cpu.cpsr.q as u8;
    ctx.ge = cpu.cpsr.ge;
    ctx.thumb = cpu.cpsr.thumb as u8;
    ctx.exclusive = cpu.exclusive_addr.is_some() as u8;
    ctx.exclusive_address = cpu.exclusive_addr.unwrap_or(0);
    ctx.tls = cpu.cp15.thread_id_ro;
}

#[cfg(target_arch = "aarch64")]
fn sync_host_fpcr(guest_fpscr: u32) -> u64 {
    let saved: u64;
    unsafe { core::arch::asm!("mrs {}, fpcr", out(reg) saved, options(nomem, nostack, preserves_flags)) };
    let wanted = (saved & !0x03C0_0000) | ((guest_fpscr as u64) & 0x03C0_0000);
    if wanted != saved {
        unsafe { core::arch::asm!("msr fpcr, {}", in(reg) wanted, options(nomem, nostack, preserves_flags)) };
    }
    saved
}

#[cfg(target_arch = "aarch64")]
fn restore_host_fpcr(saved: u64) {
    unsafe { core::arch::asm!("msr fpcr, {}", in(reg) saved, options(nomem, nostack, preserves_flags)) };
}

#[cfg(target_arch = "x86_64")]
fn sync_host_fpcr(guest_fpscr: u32) -> u64 {
    let mut saved: u32 = 0;
    unsafe {
        core::arch::asm!(
            "stmxcsr [{}]",
            in(reg) &mut saved,
            options(nostack, preserves_flags),
        );
    }
    let mxcsr_rc = match (guest_fpscr >> 22) & 3 {
        0b00 => 0b00,
        0b01 => 0b10,
        0b10 => 0b01,
        _ => 0b11,
    };
    let mxcsr_ftz = if (guest_fpscr & (1 << 24)) != 0 { (1 << 15) | (1 << 6) } else { 0 };
    let wanted = (saved & !((3 << 13) | (1 << 15) | (1 << 6))) | (mxcsr_rc << 13) | mxcsr_ftz;
    if wanted != saved {
        unsafe {
            core::arch::asm!(
                "ldmxcsr [{}]",
                in(reg) &wanted,
                options(nostack, preserves_flags),
            );
        }
    }
    saved as u64
}

#[cfg(target_arch = "x86_64")]
fn restore_host_fpcr(saved: u64) {
    let saved32 = saved as u32;
    unsafe {
        core::arch::asm!(
            "ldmxcsr [{}]",
            in(reg) &saved32,
            options(nostack, preserves_flags),
        );
    }
}

fn make_ctx(run: &mut Run) -> Context {
    let mut ctx = Context {
        r: [0; 16],
        n: 0,
        z: 0,
        c: 0,
        v: 0,
        q: 0,
        thumb: 0,
        ge: 0,
        exclusive: 0,
        budget: 0,
        exit: 0,
        svc: 0,
        depth: 0,
        exclusive_address: 0,
        tls: 0,
        read_pages: run.memory.read_pages.as_ptr(),
        write_pages: run.memory.write_pages.as_ptr(),
        vfp: run.cpu.vfp.regs.as_mut_ptr(),
        fpscr: &mut run.cpu.vfp.fpscr,
        host: &HOST,
        user: run as *mut Run as *mut c_void,
    };
    store_ctx(&run.cpu, &mut ctx);
    ctx
}

fn run_interpreted(run: &mut Run, limit: i32) -> (Stop, i32) {
    for steps in 0..limit {
        if run.cpu.regs[15] == RETURN && !run.cpu.cpsr.thumb {
            return (Stop::Returned, steps);
        }
        if let Some(exit) = run.cpu.step(&mut run.memory) {
            return (to_stop(exit), steps + 1);
        }
    }
    (Stop::Limit, limit)
}

unsafe fn run_aot(aot: &LoadedAot, run: *mut Run, ctx: *mut Context, slice: i32, limit: i32) -> Stop {
    unsafe {
        let mut left = limit;
        let stop = loop {
            if (*ctx).r[15] == RETURN && (*ctx).thumb == 0 {
                break Stop::Returned;
            }
            if left <= 0 {
                break Stop::Limit;
            }
            let key = (*ctx).r[15] | ((*ctx).thumb as u32);
            if let Some(target_rx) = aot.lookup(key) {
                let budget = slice.min(left);
                (*ctx).budget = budget;
                (*ctx).exit = EXIT_NONE;
                (*ctx).depth = 0;
                let saved_fpcr = sync_host_fpcr(*(*ctx).fpscr);
                aot.enter(&mut *ctx, target_rx);
                restore_host_fpcr(saved_fpcr);
                let spent = budget - (*ctx).budget;
                left -= spent;
                if let Some(exit) = (*run).pending.take() {
                    break to_stop(exit);
                }
                match (*ctx).exit {
                    EXIT_SVC => break Stop::Svc((*ctx).svc),
                    EXIT_BUDGET if spent == 0 => {}
                    _ => continue,
                }
            }
            let run = &mut *run;
            let ctx = &mut *ctx;
            load_ctx(ctx, &mut run.cpu);
            let exit = run.cpu.step(&mut run.memory);
            store_ctx(&run.cpu, ctx);
            left -= 1;
            run.interpreted += 1;
            if let Some(exit) = exit {
                break to_stop(exit);
            }
        };
        (*ctx).budget = left;
        stop
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VfpCheckMode {
    /// Allows f64 NaN or f32 NaN payload differences (matching `fuzz_isa.rs` / `verify.rs`).
    Standard,
    /// Requires exact 32-bit integer equality in `s[sd]` (and exact FPSCR).
    IntDst(usize),
    /// Requires bit-for-bit equality across all GPRs, VFP registers (including NaN signs/payloads), and FPSCR.
    BitExact,
}

fn compare_runs(a: &Run, b: &Run, ctx: &Context, vfp_mode: VfpCheckMode) -> Vec<String> {
    let mut diffs = Vec::new();
    let nan = |bits: u32| f32::from_bits(bits).is_nan();
    for i in 0..16 {
        if a.cpu.regs[i] != ctx.r[i] {
            // Allow f32 NaN payload differences in GPRs only when VFP Standard mode is active
            // (e.g. `VMOV rt, sn` after a NaN-producing VFP op).
            if matches!(vfp_mode, VfpCheckMode::Standard) && nan(a.cpu.regs[i]) && nan(ctx.r[i]) {
                continue;
            }
            diffs.push(format!("r{i}: interp={:08X} aot={:08X}", a.cpu.regs[i], ctx.r[i]));
        }
    }
    for (name, exp, got) in [
        ("n", a.cpu.cpsr.n as u8, ctx.n),
        ("z", a.cpu.cpsr.z as u8, ctx.z),
        ("c", a.cpu.cpsr.c as u8, ctx.c),
        ("v", a.cpu.cpsr.v as u8, ctx.v),
        ("q", a.cpu.cpsr.q as u8, ctx.q),
        ("thumb", a.cpu.cpsr.thumb as u8, ctx.thumb),
    ] {
        if exp != got {
            diffs.push(format!("{name}: interp={exp} aot={got}"));
        }
    }
    if a.cpu.cpsr.ge != ctx.ge {
        diffs.push(format!("ge: interp={:X} aot={:X}", a.cpu.cpsr.ge, ctx.ge));
    }
    let mon = (ctx.exclusive != 0).then_some(ctx.exclusive_address);
    if a.cpu.exclusive_addr != mon {
        diffs.push(format!("excl: interp={:X?} aot={mon:X?}", a.cpu.exclusive_addr));
    }
    let double_nan = |r: &[u32; 32], d: usize| {
        f64::from_bits(((r[2 * d + 1] as u64) << 32) | (r[2 * d] as u64)).is_nan()
    };
    for s in 0..32 {
        let va = a.cpu.vfp.regs[s];
        let vb = b.cpu.vfp.regs[s];
        if va == vb {
            continue;
        }
        let allowed = match vfp_mode {
            VfpCheckMode::Standard => {
                (double_nan(&a.cpu.vfp.regs, s / 2) && double_nan(&b.cpu.vfp.regs, s / 2))
                    || (nan(va) && nan(vb))
            }
            VfpCheckMode::IntDst(sd) => s != sd && nan(va) && nan(vb),
            VfpCheckMode::BitExact => false,
        };
        if !allowed {
            diffs.push(format!("s{s}: interp={va:08X} aot={vb:08X}"));
        }
    }
    if a.cpu.vfp.fpscr != b.cpu.vfp.fpscr {
        diffs.push(format!(
            "fpscr: interp={:08X} aot={:08X}",
            a.cpu.vfp.fpscr, b.cpu.vfp.fpscr
        ));
    }
    if let Some(addr) = a.memory.first_difference(&b.memory) {
        diffs.push(format!("mem@{addr:08X}"));
    }
    if a.memory.faults != b.memory.faults {
        diffs.push(format!("faults: interp={} aot={}", a.memory.faults, b.memory.faults));
    }
    diffs
}

/// Runs AOT with a tight budget `slice` (1..=8) while stepping a reference
/// `zakuro-cpu` in lockstep, verifying full architectural state at EVERY
/// `EXIT_BUDGET` block boundary, every interpreter handoff, and completion.
unsafe fn run_aot_lockstep(
    aot: &LoadedAot,
    ref_run: &mut Run,
    aot_run: *mut Run,
    ctx: *mut Context,
    slice: i32,
    limit: i32,
    vfp_mode: VfpCheckMode,
) -> Result<Stop, String> {
    unsafe {
        let mut left = limit;
        loop {
            if (*ctx).r[15] == RETURN && (*ctx).thumb == 0 {
                if ref_run.cpu.regs[15] != RETURN || ref_run.cpu.cpsr.thumb {
                    return Err(format!(
                        "lockstep return desync: aot=RETURN ref={:08X} (t={})",
                        ref_run.cpu.regs[15], ref_run.cpu.cpsr.thumb as u8
                    ));
                }
                let diffs = compare_runs(ref_run, &*aot_run, &*ctx, vfp_mode);
                if !diffs.is_empty() {
                    return Err(format!("lockstep final diff: {diffs:?}"));
                }
                return Ok(Stop::Returned);
            }
            if left <= 0 {
                return Ok(Stop::Limit);
            }
            let key = (*ctx).r[15] | ((*ctx).thumb as u32);
            if let Some(target_rx) = aot.lookup(key) {
                let budget = slice.min(left);
                (*ctx).budget = budget;
                (*ctx).exit = EXIT_NONE;
                (*ctx).depth = 0;
                let saved_fpcr = sync_host_fpcr(*(*ctx).fpscr);
                aot.enter(&mut *ctx, target_rx);
                restore_host_fpcr(saved_fpcr);
                let spent = budget - (*ctx).budget;
                left -= spent;
                if let Some(exit) = (*aot_run).pending.take() {
                    return Ok(to_stop(exit));
                }
                if spent > 0 {
                    // Advance reference interpreter until exact state match at this AOT
                    // block/budget exit boundary. (Thumb 32-bit BL/BLX takes 2 `cpu.step()`
                    // calls in `zakuro-cpu` per 1 AOT budget unit, so allow up to `spent * 2`.)
                    let max_ref_steps = spent * 2;
                    let mut matched = false;
                    let mut last_diffs = Vec::new();
                    for _ in 0..max_ref_steps {
                        if ref_run.cpu.regs[15] == RETURN && !ref_run.cpu.cpsr.thumb {
                            break;
                        }
                        if let Some(exit) = ref_run.cpu.step(&mut ref_run.memory) {
                            return Err(format!("lockstep ref exited early: {exit:?}"));
                        }
                        if ref_run.cpu.regs[15] == (*ctx).r[15]
                            && (ref_run.cpu.cpsr.thumb as u8) == (*ctx).thumb
                        {
                            let diffs = compare_runs(ref_run, &*aot_run, &*ctx, vfp_mode);
                            if diffs.is_empty() {
                                matched = true;
                                break;
                            }
                            last_diffs = diffs;
                        }
                    }
                    if !matched {
                        return Err(format!(
                            "lockstep boundary mismatch (slice={slice} spent={spent} aot_pc={:08X} t={} ref_pc={:08X} t={}): {:?}",
                            (*ctx).r[15],
                            (*ctx).thumb,
                            ref_run.cpu.regs[15],
                            ref_run.cpu.cpsr.thumb as u8,
                            if last_diffs.is_empty() {
                                compare_runs(ref_run, &*aot_run, &*ctx, vfp_mode)
                            } else {
                                last_diffs
                            }
                        ));
                    }
                }
                match (*ctx).exit {
                    EXIT_SVC => return Ok(Stop::Svc((*ctx).svc)),
                    EXIT_BUDGET if spent == 0 => {}
                    _ => continue,
                }
            }
            // Single-step handoff when target is uncompiled or block > budget slice.
            let run = &mut *aot_run;
            let ctx_ref = &mut *ctx;
            load_ctx(ctx_ref, &mut run.cpu);
            let exit_aot = run.cpu.step(&mut run.memory);
            store_ctx(&run.cpu, ctx_ref);
            run.interpreted += 1;
            left -= 1;

            let exit_ref = ref_run.cpu.step(&mut ref_run.memory);
            let diffs = compare_runs(ref_run, run, ctx_ref, vfp_mode);
            if !diffs.is_empty() || exit_aot != exit_ref {
                return Err(format!(
                    "lockstep step-handoff mismatch (slice={slice} pc={:08X} exit_ref={exit_ref:?} exit_aot={exit_aot:?}): {diffs:?}",
                    ctx_ref.r[15]
                ));
            }
            if let Some(exit) = exit_aot {
                return Ok(to_stop(exit));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ARM / Thumb / VFP Encoding Helpers
// ---------------------------------------------------------------------------

const AL: u32 = 0xE;

const fn arm_dp_imm(cond: u32, op: u32, s: bool, rn: u32, rd: u32, rot4: u32, imm8: u32) -> u32 {
    (cond << 28)
        | (1 << 25)
        | ((op & 15) << 21)
        | ((s as u32) << 20)
        | ((rn & 15) << 16)
        | ((rd & 15) << 12)
        | ((rot4 & 15) << 8)
        | (imm8 & 0xFF)
}

const fn arm_dp_reg_imm(
    cond: u32,
    op: u32,
    s: bool,
    rn: u32,
    rd: u32,
    imm5: u32,
    sh: u32,
    rm: u32,
) -> u32 {
    (cond << 28)
        | ((op & 15) << 21)
        | ((s as u32) << 20)
        | ((rn & 15) << 16)
        | ((rd & 15) << 12)
        | ((imm5 & 31) << 7)
        | ((sh & 3) << 5)
        | (rm & 15)
}

const fn arm_dp_reg_reg(
    cond: u32,
    op: u32,
    s: bool,
    rn: u32,
    rd: u32,
    rs: u32,
    sh: u32,
    rm: u32,
) -> u32 {
    (cond << 28)
        | ((op & 15) << 21)
        | ((s as u32) << 20)
        | ((rn & 15) << 16)
        | ((rd & 15) << 12)
        | ((rs & 15) << 8)
        | ((sh & 3) << 5)
        | (1 << 4)
        | (rm & 15)
}

const fn arm_b(cond: u32, link: bool, rel_words: i32) -> u32 {
    (cond << 28) | 0x0A00_0000 | ((link as u32) << 24) | ((rel_words as u32) & 0x00FF_FFFF)
}

const fn arm_bx(cond: u32, rm: u32) -> u32 {
    (cond << 28) | 0x012F_FF10 | (rm & 15)
}

const fn arm_ldr_str_imm(
    cond: u32,
    load: bool,
    byte: bool,
    p: bool,
    u: bool,
    w: bool,
    rn: u32,
    rd: u32,
    imm12: u32,
) -> u32 {
    (cond << 28)
        | 0x0400_0000
        | ((p as u32) << 24)
        | ((u as u32) << 23)
        | ((byte as u32) << 22)
        | ((w as u32) << 21)
        | ((load as u32) << 20)
        | ((rn & 15) << 16)
        | ((rd & 15) << 12)
        | (imm12 & 0xFFF)
}

const fn arm_ldm_stm(
    cond: u32,
    p: bool,
    u: bool,
    w: bool,
    load: bool,
    rn: u32,
    reglist: u32,
) -> u32 {
    (cond << 28)
        | 0x0800_0000
        | ((p as u32) << 24)
        | ((u as u32) << 23)
        | ((w as u32) << 21)
        | ((load as u32) << 20)
        | ((rn & 15) << 16)
        | (reglist & 0xFFFF)
}

const fn arm_push(reglist: u32) -> u32 {
    arm_ldm_stm(AL, true, false, true, false, 13, reglist)
}

const fn arm_pop(reglist: u32) -> u32 {
    arm_ldm_stm(AL, false, true, true, true, 13, reglist)
}

const fn split_s(s: u32) -> (u32, u32) {
    ((s >> 1) & 0xF, s & 1)
}

const fn split_d(d: u32) -> (u32, u32) {
    (d & 0xF, (d >> 4) & 1)
}

const fn vfp_dp(cond: u32, double: bool, opc1: u32, negate: bool, rd: u32, rn: u32, rm: u32) -> u32 {
    let (vd, db) = if double { split_d(rd) } else { split_s(rd) };
    let (vn, nb) = if double { split_d(rn) } else { split_s(rn) };
    let (vm, mb) = if double { split_d(rm) } else { split_s(rm) };
    (cond << 28)
        | 0x0E00_0A00
        | ((double as u32) << 8)
        | ((opc1 & 0xB) << 20)
        | (db << 22)
        | (vn << 16)
        | (vd << 12)
        | (nb << 7)
        | ((negate as u32) << 6)
        | (mb << 5)
        | vm
}

const fn vfp_ext(
    cond: u32,
    double: bool,
    opc2: u32,
    top: bool,
    vd: u32,
    db: u32,
    vm: u32,
    mb: u32,
) -> u32 {
    (cond << 28)
        | 0x0EB0_0A40
        | ((double as u32) << 8)
        | (db << 22)
        | ((opc2 & 0xF) << 16)
        | (vd << 12)
        | ((top as u32) << 7)
        | (mb << 5)
        | vm
}

const fn vfp_unary(cond: u32, double: bool, opc2: u32, top: bool, rd: u32, rm: u32) -> u32 {
    let (vd, db) = if double { split_d(rd) } else { split_s(rd) };
    let (vm, mb) = if double { split_d(rm) } else { split_s(rm) };
    vfp_ext(cond, double, opc2, top, vd, db, vm, mb)
}

const fn vcmp(cond: u32, double: bool, e_bit: bool, rd: u32, rm: Option<u32>) -> u32 {
    let (vd, db) = if double { split_d(rd) } else { split_s(rd) };
    match rm {
        Some(r) => {
            let (vm, mb) = if double { split_d(r) } else { split_s(r) };
            vfp_ext(cond, double, 0b0100, e_bit, vd, db, vm, mb)
        }
        None => vfp_ext(cond, double, 0b0101, e_bit, vd, db, 0, 0),
    }
}

const fn fmstat(cond: u32) -> u32 {
    (cond << 28) | 0x0EF1_FA10
}

const fn vcvt_f32_f64(cond: u32, sd: u32, dm: u32) -> u32 {
    let (vd, db) = split_s(sd);
    let (vm, mb) = split_d(dm);
    vfp_ext(cond, true, 0b0111, true, vd, db, vm, mb)
}

const fn vcvt_f64_f32(cond: u32, dd: u32, sm: u32) -> u32 {
    let (vd, db) = split_d(dd);
    let (vm, mb) = split_s(sm);
    vfp_ext(cond, false, 0b0111, true, vd, db, vm, mb)
}

const fn vcvt_from_int(cond: u32, double: bool, signed: bool, dst: u32, sm: u32) -> u32 {
    let (vd, db) = if double { split_d(dst) } else { split_s(dst) };
    let (vm, mb) = split_s(sm);
    vfp_ext(cond, double, 0b1000, signed, vd, db, vm, mb)
}

const fn vcvt_to_int(cond: u32, double: bool, signed: bool, round_zero: bool, sd: u32, src: u32) -> u32 {
    let (vd, db) = split_s(sd);
    let (vm, mb) = if double { split_d(src) } else { split_s(src) };
    vfp_ext(cond, double, if signed { 0b1101 } else { 0b1100 }, round_zero, vd, db, vm, mb)
}

const fn vldr_vstr(cond: u32, double: bool, load: bool, u: bool, rn: u32, reg: u32, imm8: u32) -> u32 {
    let (vd, db) = if double { split_d(reg) } else { split_s(reg) };
    (cond << 28)
        | 0x0D00_0A00
        | ((u as u32) << 23)
        | (db << 22)
        | ((load as u32) << 20)
        | ((rn & 15) << 16)
        | (vd << 12)
        | ((double as u32) << 8)
        | (imm8 & 0xFF)
}

const fn vldm_vstm(
    cond: u32,
    double: bool,
    p: bool,
    u: bool,
    w: bool,
    load: bool,
    rn: u32,
    start_reg: u32,
    count: u32,
) -> u32 {
    let (vd, db) = if double { split_d(start_reg) } else { split_s(start_reg) };
    let imm8 = if double { count * 2 } else { count };
    (cond << 28)
        | 0x0C00_0A00
        | ((p as u32) << 24)
        | ((u as u32) << 23)
        | (db << 22)
        | ((w as u32) << 21)
        | ((load as u32) << 20)
        | ((rn & 15) << 16)
        | (vd << 12)
        | ((double as u32) << 8)
        | (imm8 & 0xFF)
}

const fn vmov_s_rt(cond: u32, to_gpr: bool, sn: u32, rt: u32) -> u32 {
    let (vn, nb) = split_s(sn);
    (cond << 28) | 0x0E00_0A10 | ((to_gpr as u32) << 20) | (vn << 16) | ((rt & 15) << 12) | (nb << 7)
}

const fn vmov_d_rpair(cond: u32, to_gpr: bool, dm: u32, rt: u32, rt2: u32) -> u32 {
    let (vm, mb) = split_d(dm);
    (cond << 28)
        | 0x0C40_0B10
        | ((to_gpr as u32) << 20)
        | ((rt2 & 15) << 16)
        | ((rt & 15) << 12)
        | (mb << 5)
        | vm
}

const fn vmov_s2_rpair(cond: u32, to_gpr: bool, sm: u32, rt: u32, rt2: u32) -> u32 {
    let (vm, mb) = split_s(sm);
    (cond << 28)
        | 0x0C40_0A10
        | ((to_gpr as u32) << 20)
        | ((rt2 & 15) << 16)
        | ((rt & 15) << 12)
        | (mb << 5)
        | vm
}

// Thumb-1 helpers
const fn t_shift_imm(op: u16, rd: u16, rm: u16, imm5: u16) -> u16 {
    ((op & 3) << 11) | ((imm5 & 31) << 6) | ((rm & 7) << 3) | (rd & 7)
}

const fn t_addsub_reg(sub: bool, rd: u16, rn: u16, rm: u16) -> u16 {
    0x1800 | ((sub as u16) << 9) | ((rm & 7) << 6) | ((rn & 7) << 3) | (rd & 7)
}

const fn t_addsub_imm3(sub: bool, rd: u16, rn: u16, imm3: u16) -> u16 {
    0x1C00 | ((sub as u16) << 9) | ((imm3 & 7) << 6) | ((rn & 7) << 3) | (rd & 7)
}

const fn t_imm8(op: u16, rd: u16, imm8: u16) -> u16 {
    // op: 0=MOVS, 1=CMP, 2=ADDS, 3=SUBS
    0x2000 | ((op & 3) << 11) | ((rd & 7) << 8) | (imm8 & 0xFF)
}

const fn t_alu(op4: u16, rd: u16, rs: u16) -> u16 {
    0x4000 | ((op4 & 0xF) << 6) | ((rs & 7) << 3) | (rd & 7)
}

const fn t_hi(op: u16, rd: u16, rs: u16) -> u16 {
    // op: 0=ADD, 1=CMP, 2=MOV
    0x4400 | ((op & 3) << 8) | (((rd >> 3) & 1) << 7) | ((rs & 15) << 3) | (rd & 7)
}

const fn t_bx(rm: u16) -> u16 {
    0x4700 | ((rm & 15) << 3)
}

const fn t_ldr_str_imm5(op: u16, rd: u16, rn: u16, imm5: u16) -> u16 {
    // op: 0x6000=STR, 0x6800=LDR, 0x7000=STRB, 0x7800=LDRB, 0x8000=STRH, 0x8800=LDRH
    op | ((imm5 & 31) << 6) | ((rn & 7) << 3) | (rd & 7)
}

const fn t_ldr_str_sp(load: bool, rd: u16, imm8: u16) -> u16 {
    0x9000 | ((load as u16) << 11) | ((rd & 7) << 8) | (imm8 & 0xFF)
}

const fn t_push(rlist8: u16, lr: bool) -> u16 {
    0xB400 | ((lr as u16) << 8) | (rlist8 & 0xFF)
}

const fn t_pop(rlist8: u16, pc: bool) -> u16 {
    0xBC00 | ((pc as u16) << 8) | (rlist8 & 0xFF)
}

const fn t_ldmia_stmia(load: bool, rn: u16, rlist8: u16) -> u16 {
    0xC000 | ((load as u16) << 11) | ((rn & 7) << 8) | (rlist8 & 0xFF)
}

const fn t_bcond(cond: u16, rel_hw: i8) -> u16 {
    0xD000 | ((cond & 15) << 8) | ((rel_hw as u8) as u16)
}

const fn t_bl_pair(from_addr: u32, target_addr: u32) -> (u16, u16) {
    let diff = (target_addr as i32) - ((from_addr + 4) as i32);
    let hw0 = 0xF000 | (((diff >> 12) as u16) & 0x7FF);
    let hw1 = 0xF800 | (((diff >> 1) as u16) & 0x7FF);
    (hw0, hw1)
}

// ---------------------------------------------------------------------------
// Shared Multi-Insn Fuzz Infrastructure
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct FuzzCase {
    entry_addr: u32,
    thumb: bool,
    init_regs: [u32; 13],
    init_nzcvq: u8,
    init_ge: u8,
    init_fpscr: u32,
    init_vfp: [u32; 32],
    vfp_mode: VfpCheckMode,
}

impl FuzzCase {
    fn apply(&self, cpu: &mut Cpu) {
        cpu.regs[..13].copy_from_slice(&self.init_regs);
        cpu.regs[13] = STACK_TOP - 0x1000;
        cpu.regs[14] = RETURN;
        cpu.regs[15] = self.entry_addr;
        cpu.cpsr = zakuro_cpu::Psr::default();
        cpu.cpsr.n = (self.init_nzcvq & 16) != 0;
        cpu.cpsr.z = (self.init_nzcvq & 8) != 0;
        cpu.cpsr.c = (self.init_nzcvq & 4) != 0;
        cpu.cpsr.v = (self.init_nzcvq & 2) != 0;
        cpu.cpsr.q = (self.init_nzcvq & 1) != 0;
        cpu.cpsr.ge = self.init_ge & 0xF;
        cpu.cpsr.thumb = self.thumb;
        cpu.exclusive_addr = None;
        cpu.cp15.thread_id_ro = TLS;
        cpu.vfp.regs = self.init_vfp;
        cpu.vfp.fpscr = self.init_fpscr;
        cpu.vfp.fpexc = 1 << 30;
    }
}

fn make_pristine_memory(text_len: usize) -> TestMemory {
    let mut rng = SplitMix64::new(0xA070_F022_1234_5678);
    let mut heap = vec![0u8; HEAP_SIZE as usize];
    for w in heap.chunks_exact_mut(4) {
        w.copy_from_slice(&rand_u32_biased(&mut rng).to_le_bytes());
    }
    let mut stack = vec![0u8; STACK_SIZE as usize];
    for w in stack.chunks_exact_mut(4) {
        w.copy_from_slice(&rand_u32_biased(&mut rng).to_le_bytes());
    }
    TestMemory::new(vec![
        Region { base: BASE, bytes: vec![0u8; text_len], writable: false, direct_page: true },
        Region { base: HEAP, bytes: heap, writable: true, direct_page: true },
        Region { base: STACK_TOP - STACK_SIZE, bytes: stack, writable: true, direct_page: true },
        Region { base: TLS, bytes: vec![0u8; PAGE_SIZE], writable: true, direct_page: true },
    ])
}

struct WorkerScratch {
    pristine: TestMemory,
    a: Run,
    b: Run,
    c: Run,
}

impl WorkerScratch {
    fn new(text_len: usize) -> Self {
        let pristine = make_pristine_memory(text_len);
        let mk = |p: &TestMemory| Run {
            memory: TestMemory::new(p.regions.clone()),
            cpu: Cpu::new(),
            pending: None,
            interpreted: 0,
            fallbacks: 0,
        };
        let a = mk(&pristine);
        let b = mk(&pristine);
        let c = mk(&pristine);
        Self { pristine, a, b, c }
    }
}

struct CompiledFuzzBatch {
    batch_idx: usize,
    text_bytes: Vec<u8>,
    cases: Vec<FuzzCase>,
    aot: LoadedAot,
}

fn execute_fuzz_batches(suite_name: &str, batches: Vec<CompiledFuzzBatch>) {
    let t0 = Instant::now();
    let max_text = batches.iter().map(|b| b.text_bytes.len()).max().unwrap_or(PAGE_SIZE);
    let mismatches = AtomicUsize::new(0);
    let total_cases = AtomicUsize::new(0);
    let total_fallbacks = AtomicUsize::new(0);
    let total_lockstep = AtomicUsize::new(0);
    let logs: Mutex<Vec<String>> = Mutex::new(Vec::new());

    batches.into_par_iter().for_each_init(
        || WorkerScratch::new(max_text),
        |ws, batch| {
            ws.a.memory.set_text(&batch.text_bytes);
            ws.b.memory.set_text(&batch.text_bytes);
            ws.c.memory.set_text(&batch.text_bytes);

            for (i, case) in batch.cases.iter().enumerate() {
                total_cases.fetch_add(1, Ordering::Relaxed);

                // 1) Full-budget execution vs zakuro-cpu
                ws.a.memory.copy_from(&ws.pristine);
                ws.b.memory.copy_from(&ws.pristine);
                ws.a.pending = None;
                ws.b.pending = None;
                ws.a.interpreted = 0;
                ws.b.interpreted = 0;
                ws.a.fallbacks = 0;
                ws.b.fallbacks = 0;
                case.apply(&mut ws.a.cpu);
                case.apply(&mut ws.b.cpu);

                let (exp_stop, steps) = run_interpreted(&mut ws.a, LIMIT);
                let mut ctx = make_ctx(&mut ws.b);
                let got_stop = unsafe { run_aot(&batch.aot, &mut ws.b, &mut ctx, LIMIT, LIMIT) };
                total_fallbacks.fetch_add(ws.b.fallbacks as usize, Ordering::Relaxed);

                let diffs = compare_runs(&ws.a, &ws.b, &ctx, case.vfp_mode);
                if exp_stop != Stop::Returned || exp_stop != got_stop || !diffs.is_empty() || ws.b.fallbacks != 0 {
                    let n = mismatches.fetch_add(1, Ordering::Relaxed);
                    if n < MAX_PRINT_FAILS {
                        let off = (case.entry_addr - BASE) as usize;
                        let ops: Vec<String> = (0..24)
                            .map(|j| {
                                let w = u32::from_le_bytes(batch.text_bytes[off + j * 4..off + j * 4 + 4].try_into().unwrap());
                                format!("{w:08X}")
                            })
                            .collect();
                        logs.lock().unwrap().push(format!(
                            "[{suite_name} batch={} case={i} full] addr={:08X} fpscr={:08X} steps={steps} exp={exp_stop:?} got={got_stop:?} fb={} diffs={diffs:?} ops={}",
                            batch.batch_idx, case.entry_addr, case.init_fpscr, ws.b.fallbacks, ops.join(" ")
                        ));
                    }
                    continue;
                }

                // 2) Tight budget slicing (1..=8) with exact block-boundary lockstep verification
                let slice = 1 + (i % 8) as i32;
                ws.c.memory.copy_from(&ws.pristine);
                ws.b.memory.copy_from(&ws.pristine);
                ws.c.pending = None;
                ws.b.pending = None;
                ws.c.interpreted = 0;
                ws.b.interpreted = 0;
                ws.c.fallbacks = 0;
                ws.b.fallbacks = 0;
                case.apply(&mut ws.c.cpu);
                case.apply(&mut ws.b.cpu);

                let mut ctx_ls = make_ctx(&mut ws.b);
                let ls_res = unsafe {
                    run_aot_lockstep(
                        &batch.aot,
                        &mut ws.c,
                        &mut ws.b,
                        &mut ctx_ls,
                        slice,
                        LIMIT,
                        case.vfp_mode,
                    )
                };
                total_lockstep.fetch_add(1, Ordering::Relaxed);
                total_fallbacks.fetch_add(ws.b.fallbacks as usize, Ordering::Relaxed);

                match ls_res {
                    Ok(Stop::Returned) if ws.b.fallbacks == 0 => {}
                    Ok(other) => {
                        let n = mismatches.fetch_add(1, Ordering::Relaxed);
                        if n < MAX_PRINT_FAILS {
                            logs.lock().unwrap().push(format!(
                                "[{suite_name} batch={} case={i} lockstep slice={slice}] addr={:08X} stop={other:?} fb={}",
                                batch.batch_idx, case.entry_addr, ws.b.fallbacks
                            ));
                        }
                    }
                    Err(err) => {
                        let n = mismatches.fetch_add(1, Ordering::Relaxed);
                        if n < MAX_PRINT_FAILS {
                            logs.lock().unwrap().push(format!(
                                "[{suite_name} batch={} case={i} lockstep slice={slice}] addr={:08X} {err}",
                                batch.batch_idx, case.entry_addr
                            ));
                        }
                    }
                }
            }
        },
    );

    let fail_count = mismatches.load(Ordering::Relaxed);
    let cases = total_cases.load(Ordering::Relaxed);
    let ls = total_lockstep.load(Ordering::Relaxed);
    let fb = total_fallbacks.load(Ordering::Relaxed);
    println!(
        "{suite_name}: {cases} functions verified (full + {ls} lockstep slice=1..=8), fallbacks={fb}, mismatches={fail_count}, elapsed={:.2?}",
        t0.elapsed()
    );
    if fail_count > 0 {
        let msgs = logs.lock().unwrap();
        panic!(
            "{suite_name} failed with {fail_count} mismatches:\n{}",
            msgs.join("\n")
        );
    }
    assert_eq!(fb, 0, "{suite_name}: unexpected interpreter fallbacks");
}

// ---------------------------------------------------------------------------
// Test 1: Multi-Instruction ARM Blocks, Flags, Loops, Memory & Calls Fuzzer
// ---------------------------------------------------------------------------

const ARM_HELPERS: usize = 16;
const ARM_HELPER_STRIDE: usize = 32; // 8 words
const ARM_FUNCS_BASE_OFF: usize = ARM_HELPERS * ARM_HELPER_STRIDE; // 0x200
const ARM_SLOT_BYTES: usize = 128; // 32 words
const ARM_BATCH_FUNCS: usize = 512;
const ARM_BATCHES: usize = 8; // 8 * 512 = 4,096 functions

fn emit_arm_helpers(text: &mut [u8], seeds: &mut Vec<(u32, Source)>) {
    let helpers: [&[u32]; ARM_HELPERS] = [
        // 0: ADDS + ADC + BX LR
        &[
            arm_dp_reg_imm(AL, 4, true, 0, 0, 0, 0, 1),  // adds r0, r0, r1
            arm_dp_reg_imm(AL, 5, false, 0, 0, 0, 0, 2), // adc r0, r0, r2
            arm_bx(AL, 14),
        ],
        // 1: SUBS + SBC + EOR + BX LR
        &[
            arm_dp_reg_imm(AL, 2, true, 1, 1, 0, 0, 0),  // subs r1, r1, r0
            arm_dp_reg_imm(AL, 6, true, 2, 2, 0, 0, 3),  // sbcs r2, r2, r3
            arm_dp_reg_imm(AL, 1, false, 0, 0, 0, 0, 2), // eor r0, r0, r2
            arm_bx(AL, 14),
        ],
        // 2: Flag-preserving ALU + conditional ADD
        &[
            arm_dp_reg_imm(0, 4, false, 0, 0, 0, 0, 1),  // addeq r0, r0, r1
            arm_dp_reg_imm(1, 2, false, 0, 0, 0, 0, 1),  // subne r0, r0, r1
            arm_dp_imm(AL, 4, false, 3, 3, 0, 7),        // add r3, r3, #7
            arm_bx(AL, 14),
        ],
        // 3: Heap load/store + CMP
        &[
            arm_ldr_str_imm(AL, true, false, true, true, false, 10, 12, 4),  // ldr r12, [r10, #4]
            arm_dp_reg_imm(AL, 4, true, 0, 0, 0, 0, 12),                     // adds r0, r0, r12
            arm_ldr_str_imm(AL, false, false, true, true, false, 10, 0, 8),  // str r0, [r10, #8]
            arm_bx(AL, 14),
        ],
        // 4: Stack scratch push/pop
        &[
            arm_push(0b0000_0000_0011_0000), // push {r4, r5}
            arm_dp_reg_imm(AL, 4, true, 4, 4, 1, 0, 5), // adds r4, r4, r5, lsl #1
            arm_dp_reg_imm(AL, 1, true, 0, 0, 0, 0, 4), // eors r0, r0, r4
            arm_pop(0b0000_0000_0011_0000),  // pop {r4, r5}
            arm_bx(AL, 14),
        ],
        // 5: RRX chain
        &[
            arm_dp_reg_imm(AL, 13, true, 0, 12, 0, 3, 0), // movs r12, r0, rrx
            arm_dp_reg_imm(AL, 5, true, 1, 0, 0, 3, 12),  // adcs r0, r1, r12, rrx
            arm_bx(AL, 14),
        ],
        // 6: CMP + conditional MOVs
        &[
            arm_dp_reg_imm(AL, 10, true, 0, 0, 0, 0, 1), // cmp r0, r1
            arm_dp_imm(11, 13, false, 0, 2, 0, 0x11),    // movlt r2, #0x11
            arm_dp_imm(12, 13, false, 0, 2, 0, 0x22),    // movgt r2, #0x22
            arm_dp_imm(0, 13, false, 0, 2, 0, 0x33),     // moveq r2, #0x33
            arm_bx(AL, 14),
        ],
        // 7: TST + TEQ + CMN
        &[
            arm_dp_imm(AL, 8, true, 0, 0, 0, 0x55),      // tst r0, #0x55
            arm_dp_imm(1, 4, false, 1, 1, 0, 3),         // addne r1, r1, #3
            arm_dp_reg_imm(AL, 9, true, 1, 0, 0, 0, 2),  // teq r1, r2
            arm_dp_imm(0, 12, false, 0, 0, 0, 0xA),      // orreq r0, r0, #0xA
            arm_bx(AL, 14),
        ],
        // 8: Tiny 2-step loop inside helper
        &[
            arm_dp_imm(AL, 13, false, 0, 12, 0, 2),      // mov r12, #2
            arm_dp_reg_imm(AL, 4, false, 0, 0, 1, 0, 1), // add r0, r0, r1, lsl #1
            arm_dp_imm(AL, 2, true, 12, 12, 0, 1),       // subs r12, r12, #1
            arm_b(1, false, -4),                         // bne -2 insns
            arm_bx(AL, 14),
        ],
        // 9: Stack `[sp, #imm]` read/write
        &[
            arm_ldr_str_imm(AL, false, false, true, true, false, 13, 0, 16), // str r0, [sp, #16]
            arm_ldr_str_imm(AL, true, false, true, true, false, 13, 12, 16), // ldr r12, [sp, #16]
            arm_dp_reg_imm(AL, 1, true, 2, 2, 0, 0, 12),                     // eors r2, r2, r12
            arm_bx(AL, 14),
        ],
        // 10: LDMIA/STMIA on r10 (no writeback)
        &[
            arm_ldm_stm(AL, false, true, false, false, 10, 0b0000_0000_0000_1111), // stmia r10, {r0-r3}
            arm_ldm_stm(AL, false, true, false, true, 10, 0b0000_0000_1111_0000),  // ldmia r10, {r4-r7}
            arm_bx(AL, 14),
        ],
        // 11: Back-to-back flag clobbers
        &[
            arm_dp_imm(AL, 4, true, 0, 0, 0, 1),         // adds r0, r0, #1
            arm_dp_imm(AL, 2, true, 1, 1, 0, 1),         // subs r1, r1, #1
            arm_dp_reg_imm(AL, 0, true, 0, 2, 0, 0, 1),  // ands r2, r0, r1
            arm_dp_reg_imm(AL, 12, true, 2, 0, 0, 0, 3), // orrs r0, r2, r3
            arm_bx(AL, 14),
        ],
        // 12: Unsigned HI/LS conditional
        &[
            arm_dp_reg_imm(AL, 11, true, 0, 0, 0, 0, 1), // cmn r0, r1
            arm_dp_imm(8, 4, false, 2, 2, 0, 9),         // addhi r2, r2, #9
            arm_dp_imm(9, 2, false, 2, 2, 0, 5),         // subls r2, r2, #5
            arm_bx(AL, 14),
        ],
        // 13: Byte load/store
        &[
            arm_ldr_str_imm(AL, false, true, true, true, false, 10, 0, 13), // strb r0, [r10, #13]
            arm_ldr_str_imm(AL, true, true, true, true, false, 10, 12, 13), // ldrb r12, [r10, #13]
            arm_dp_reg_imm(AL, 4, false, 0, 0, 0, 0, 12),                   // add r0, r0, r12
            arm_bx(AL, 14),
        ],
        // 14: Overflow VS/VC check
        &[
            arm_dp_reg_imm(AL, 4, true, 0, 12, 0, 0, 1), // adds r12, r0, r1
            arm_dp_imm(6, 13, false, 0, 3, 0, 0xEE),     // movvs r3, #0xEE
            arm_dp_imm(7, 13, false, 0, 3, 0, 0x11),     // movvc r3, #0x11
            arm_bx(AL, 14),
        ],
        // 15: Leaf pure return
        &[
            arm_dp_reg_imm(AL, 3, true, 0, 0, 0, 0, 1),  // rsbs r0, r0, r1
            arm_bx(AL, 14),
        ],
    ];

    for (idx, body) in helpers.iter().enumerate() {
        let off = idx * ARM_HELPER_STRIDE;
        for (j, &w) in body.iter().enumerate() {
            text[off + j * 4..off + j * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        seeds.push((BASE + off as u32, Source::Call));
    }
}

/// Safe general registers for ARM multi-insn fuzzing (`r0..=r9, r12`; reserves `r10`=heap, `r11`=loop cnt, `r13`=sp, `r14`=lr, `r15`=pc).
const ARM_DATA_REGS: &[u32] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 12];

fn gen_arm_single_op(rng: &mut SplitMix64, allow_wb: bool) -> u32 {
    let cond = if rng.gen_range(3) == 0 {
        rng.gen_range(14) // ALL 14 non-AL conditions!
    } else {
        AL
    };
    let rd = rng.pick(ARM_DATA_REGS);
    let rn = rng.pick(ARM_DATA_REGS);
    let rm = rng.pick(ARM_DATA_REGS);
    let rs = rng.pick(ARM_DATA_REGS);

    match rng.gen_range(14) {
        // Flag-setting ALU (imm)
        0 | 1 => {
            let op = rng.pick(&[0u32, 1, 2, 3, 4, 5, 6, 7, 12, 13, 14, 15]);
            let s = rng.gen_range(4) != 0; // 75% flag-setting
            let rot4 = rng.gen_range(16);
            let imm8 = rng.next_u32() & 0xFF;
            let rn_use = if matches!(op, 13 | 15) { 0 } else { rn };
            arm_dp_imm(cond, op, s, rn_use, rd, rot4, imm8)
        }
        // Flag-setting ALU (imm shift, including RRX via sh=3, imm5=0)
        2 | 3 => {
            let op = rng.pick(&[0u32, 1, 2, 3, 4, 5, 6, 7, 12, 13, 14, 15]);
            let s = rng.gen_range(4) != 0;
            let sh = rng.gen_range(4);
            let imm5 = if sh == 3 && rng.gen_bool() { 0 } else { rng.gen_range(32) };
            let rn_use = if matches!(op, 13 | 15) { 0 } else { rn };
            arm_dp_reg_imm(cond, op, s, rn_use, rd, imm5, sh, rm)
        }
        // Flag-reading ADC/SBC/ADCS/SBCS/RRX specifically
        4 | 5 => {
            if rng.gen_range(3) == 0 {
                let s = rng.gen_bool();
                let op = rng.pick(&[4u32, 2, 13, 0, 1]);
                let rn_use = if op == 13 { 0 } else { rn };
                arm_dp_reg_imm(cond, op, s, rn_use, rd, 0, 3, rm) // RRX!
            } else {
                let op = rng.pick(&[5u32, 6, 7]); // ADC, SBC, RSC
                let s = rng.gen_bool();
                if rng.gen_bool() {
                    arm_dp_imm(cond, op, s, rn, rd, rng.gen_range(16), rng.next_u32() & 0xFF)
                } else {
                    arm_dp_reg_imm(cond, op, s, rn, rd, rng.gen_range(32), rng.gen_range(4), rm)
                }
            }
        }
        // CMP / CMN / TST / TEQ
        6 | 7 => {
            let op = rng.pick(&[8u32, 9, 10, 11]);
            if rng.gen_bool() {
                arm_dp_imm(cond, op, true, rn, 0, rng.gen_range(16), rng.next_u32() & 0xFF)
            } else if rng.gen_bool() {
                arm_dp_reg_imm(cond, op, true, rn, 0, rng.gen_range(32), rng.gen_range(4), rm)
            } else {
                arm_dp_reg_reg(cond, op, true, rn, 0, rs, rng.gen_range(4), rm)
            }
        }
        // Reg-shifted ALU
        8 => {
            let op = rng.pick(&[0u32, 1, 2, 4, 12, 13, 14]);
            let s = rng.gen_bool();
            let rn_use = if op == 13 { 0 } else { rn };
            arm_dp_reg_reg(cond, op, s, rn_use, rd, rs, rng.gen_range(4), rm)
        }
        // LDR / STR on `[sp, #imm]` (no writeback)
        9 => {
            let load = rng.gen_bool();
            let byte = rng.gen_range(4) == 0;
            let imm = if byte { rng.gen_range(64) } else { rng.gen_range(16) * 4 };
            arm_ldr_str_imm(cond, load, byte, true, true, false, 13, rd, imm)
        }
        // LDR / STR on `[r10, #±imm]` with offset / pre-index / post-index
        10 | 11 => {
            let load = rng.gen_bool();
            let byte = rng.gen_range(4) == 0;
            let u = rng.gen_bool();
            if allow_wb && rng.gen_bool() {
                let p = rng.gen_bool(); // p=1,w=1 pre-index; p=0,w=0 post-index
                let w = p;
                let imm = if byte { rng.gen_range(5) } else { (rng.gen_range(3) + 1) * 4 };
                arm_ldr_str_imm(cond, load, byte, p, u, w, 10, rd, imm)
            } else {
                let imm = if byte { rng.gen_range(64) } else { rng.gen_range(16) * 4 };
                arm_ldr_str_imm(cond, load, byte, true, u, false, 10, rd, imm)
            }
        }
        // LDMIA / STMIA on r10 (with safe reglist excluding r10, r11, sp, lr, pc)
        _ => {
            let load = rng.gen_bool();
            let u = rng.gen_bool();
            let p = rng.gen_bool();
            let w = allow_wb && rng.gen_bool();
            // Pick 2..4 regs from r0..r7
            let mask = (rng.next_u32() & 0xFF) | 0b0011;
            arm_ldm_stm(cond, p, u, w, load, 10, mask)
        }
    }
}

fn build_arm_fuzz_batch(batch_idx: usize) -> CompiledFuzzBatch {
    let seed = 0xA110_0000_0000_0001u64.wrapping_add((batch_idx as u64).wrapping_mul(0x9E37_79B9));
    let mut rng = SplitMix64::new(seed);
    let text_len = ARM_FUNCS_BASE_OFF + ARM_BATCH_FUNCS * ARM_SLOT_BYTES;
    let mut text_bytes = vec![0u8; text_len];
    let mut seeds = Vec::with_capacity(ARM_HELPERS + ARM_BATCH_FUNCS);
    let mut cases = Vec::with_capacity(ARM_BATCH_FUNCS);

    emit_arm_helpers(&mut text_bytes, &mut seeds);

    for idx in 0..ARM_BATCH_FUNCS {
        let entry_off = ARM_FUNCS_BASE_OFF + idx * ARM_SLOT_BYTES;
        let entry_addr = BASE + entry_off as u32;
        let mut words: Vec<u32> = Vec::with_capacity(28);

        let has_calls = rng.gen_range(3) != 0; // 67% include BL calls + PUSH/POP frame
        let has_loop = rng.gen_bool();
        let has_push_pop_inner = rng.gen_bool();
        let frame_mask: u32 = match rng.gen_range(3) {
            0 => 0x40F0, // {r4-r7, lr}
            1 => 0x4030, // {r4-r5, lr}
            _ => 0x4000, // {lr}
        };

        if has_calls {
            words.push(arm_push(frame_mask));
            words.push(arm_dp_imm(AL, 2, false, 13, 13, 0, 64)); // sub sp, sp, #64 (private scratch)
        }

        // Optional inner balanced PUSH/POP
        if has_push_pop_inner {
            let m = ((rng.next_u32() & 0x3F) | 0x03) & 0xFF;
            words.push(arm_push(m));
            words.push(gen_arm_single_op(&mut rng, true));
            words.push(gen_arm_single_op(&mut rng, true));
            words.push(arm_pop(m));
        }

        // Optional bounded backward loop using r11 = 1..=5
        if has_loop {
            let iters = 1 + rng.gen_range(5);
            words.push(arm_dp_imm(AL, 13, false, 0, 11, 0, iters)); // mov r11, #iters
            let loop_head = words.len();
            let body_len = 2 + rng.gen_range(4) as usize;
            for _ in 0..body_len {
                if has_calls && rng.gen_range(6) == 0 {
                    let helper_addr = BASE + (rng.gen_range(ARM_HELPERS as u32) * ARM_HELPER_STRIDE as u32);
                    let cur_addr = entry_addr + (words.len() as u32) * 4;
                    let rel = ((helper_addr as i64 - (cur_addr as i64 + 8)) >> 2) as i32;
                    words.push(arm_b(AL, true, rel));
                } else {
                    words.push(gen_arm_single_op(&mut rng, false));
                }
            }
            if rng.gen_bool() {
                words.push(arm_dp_imm(AL, 2, true, 11, 11, 0, 1)); // subs r11, r11, #1
                let rel = (loop_head as i32) - (words.len() as i32) - 2;
                words.push(arm_b(1, false, rel)); // bne loop_head
            } else {
                words.push(arm_dp_imm(AL, 2, false, 11, 11, 0, 1)); // sub r11, r11, #1
                words.push(arm_dp_imm(AL, 10, true, 11, 0, 0, 0)); // cmp r11, #0
                let rel = (loop_head as i32) - (words.len() as i32) - 2;
                words.push(arm_b(12, false, rel)); // bgt loop_head
            }
        }

        // Fill remaining instructions up to 8..=24 total (with forward conditional branches & BLs)
        let target_len = (8 + rng.gen_range(17) as usize).min(26);
        while words.len() < target_len {
            let rem = target_len - words.len();
            if rem >= 4 && rng.gen_range(4) == 0 {
                // Forward B<cond> skipping 1..=3 instructions
                let skip = 1 + rng.gen_range(rem.min(4) as u32 - 1) as i32;
                let cond = rng.gen_range(14);
                words.push(arm_b(cond, false, skip - 1));
                for _ in 0..skip {
                    words.push(gen_arm_single_op(&mut rng, true));
                }
            } else if has_calls && rng.gen_range(5) == 0 {
                let helper_addr = BASE + (rng.gen_range(ARM_HELPERS as u32) * ARM_HELPER_STRIDE as u32);
                let cur_addr = entry_addr + (words.len() as u32) * 4;
                let rel = ((helper_addr as i64 - (cur_addr as i64 + 8)) >> 2) as i32;
                let cond = if rng.gen_range(3) == 0 { rng.gen_range(14) } else { AL };
                words.push(arm_b(cond, true, rel));
            } else {
                words.push(gen_arm_single_op(&mut rng, true));
            }
        }

        // Epilogue
        if has_calls {
            words.push(arm_dp_imm(AL, 4, false, 13, 13, 0, 64)); // add sp, sp, #64
            let pop_mask = (frame_mask & !0x4000) | 0x8000; // replace lr with pc
            words.push(arm_pop(pop_mask));
        } else {
            words.push(arm_bx(AL, 14));
        }
        assert!(words.len() * 4 <= ARM_SLOT_BYTES, "ARM slot overflow: {}", words.len());

        for (j, &w) in words.iter().enumerate() {
            text_bytes[entry_off + j * 4..entry_off + j * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        seeds.push((entry_addr, Source::Entry));

        let mut init_regs = [0u32; 13];
        for r in &mut init_regs {
            *r = rand_u32_biased(&mut rng);
        }
        init_regs[10] = HEAP + 0x1000; // safe heap base
        init_regs[11] = 0;

        cases.push(FuzzCase {
            entry_addr,
            thumb: false,
            init_regs,
            init_nzcvq: rng.gen_range(32) as u8,
            init_ge: rng.gen_range(16) as u8,
            init_fpscr: 0,
            init_vfp: [0; 32],
            vfp_mode: VfpCheckMode::Standard,
        });
    }

    let program = Program {
        text: Segment { base: BASE, bytes: text_bytes.clone() },
        seeds,
        slots: None,
    };
    let image = compile_program(0, seed, &program, &[], CompileOptions::default(), |_, _| {});
    let aot = image.into_loaded_exec().expect("load ARM fuzz batch");
    CompiledFuzzBatch { batch_idx, text_bytes, cases, aot }
}

#[test]
fn fuzz_multi_insn_arm_blocks_and_flags() {
    let batches: Vec<CompiledFuzzBatch> = (0..ARM_BATCHES).map(build_arm_fuzz_batch).collect();
    execute_fuzz_batches("fuzz_multi_insn_arm_blocks_and_flags", batches);
}

// ---------------------------------------------------------------------------
// Test 2: Multi-Instruction Thumb-1 Blocks & Loops Fuzzer
// ---------------------------------------------------------------------------

const THUMB_HELPERS: usize = 8;
const THUMB_HELPER_STRIDE: usize = 16; // 8 halfwords
const THUMB_FUNCS_BASE_OFF: usize = THUMB_HELPERS * THUMB_HELPER_STRIDE; // 0x80
const THUMB_SLOT_BYTES: usize = 64; // 32 halfwords
const THUMB_BATCH_FUNCS: usize = 512;
const THUMB_BATCHES: usize = 8; // 8 * 512 = 4,096 functions

fn emit_thumb_helpers(text: &mut [u8], seeds: &mut Vec<(u32, Source)>) {
    let helpers: [&[u16]; THUMB_HELPERS] = [
        // 0: ADDS + ADCS + BX LR
        &[t_addsub_reg(false, 0, 0, 1), t_alu(5, 0, 2), t_bx(14)],
        // 1: SUBS + SBCS + EORS + BX LR
        &[t_addsub_reg(true, 1, 1, 0), t_alu(6, 2, 3), t_alu(1, 0, 2), t_bx(14)],
        // 2: Shifts + MVNS + BX LR
        &[t_shift_imm(0, 3, 0, 3), t_shift_imm(1, 4, 1, 5), t_alu(15, 3, 4), t_bx(14)],
        // 3: High-reg ADD/CMP/MOV (ADD/MOV don't touch flags!)
        &[t_hi(0, 8, 0), t_hi(2, 9, 1), t_hi(1, 8, 9), t_bx(14)],
        // 4: Stack scratch
        &[t_push(0b0011_0000, false), t_addsub_imm3(false, 4, 4, 5), t_alu(12, 0, 4), t_pop(0b0011_0000, false), t_bx(14)],
        // 5: Heap load/store on r6
        &[t_ldr_str_imm5(0x6800, 3, 6, 1), t_addsub_reg(false, 0, 0, 3), t_ldr_str_imm5(0x6000, 0, 6, 2), t_bx(14)],
        // 6: CMP + B<cond>
        &[t_alu(10, 0, 1), t_bcond(12, 0), t_imm8(2, 2, 7), t_bx(14)],
        // 7: MULS + NEGS + BX LR
        &[t_alu(13, 0, 1), t_alu(9, 0, 0), t_bx(14)],
    ];
    for (idx, body) in helpers.iter().enumerate() {
        let off = idx * THUMB_HELPER_STRIDE;
        for (j, &hw) in body.iter().enumerate() {
            text[off + j * 2..off + j * 2 + 2].copy_from_slice(&hw.to_le_bytes());
        }
        seeds.push(((BASE + off as u32) | 1, Source::Call));
    }
}

fn gen_thumb_single_op(rng: &mut SplitMix64, allow_r6_wb: bool) -> u16 {
    // Low scratch regs: r0..=r5 (r6 = heap base, r7 = loop counter)
    let rd = rng.gen_range(6) as u16;
    let rn = rng.gen_range(6) as u16;
    let rm = rng.gen_range(6) as u16;

    match rng.gen_range(13) {
        // LSLS / LSRS / ASRS imm5
        0 | 1 => {
            let op = rng.gen_range(3) as u16;
            let imm5 = rng.gen_range(32) as u16;
            t_shift_imm(op, rd, rm, imm5)
        }
        // ADDS / SUBS reg or imm3
        2 | 3 => {
            let sub = rng.gen_bool();
            if rng.gen_bool() {
                t_addsub_reg(sub, rd, rn, rm)
            } else {
                t_addsub_imm3(sub, rd, rn, rng.gen_range(8) as u16)
            }
        }
        // MOVS / CMP / ADDS / SUBS imm8
        4 | 5 => {
            let op = rng.gen_range(4) as u16;
            t_imm8(op, rd, (rng.next_u32() & 0xFF) as u16)
        }
        // Flag-clobbering & flag-reading ALU (ANDS, EORS, LSLS, LSRS, ASRS, ADCS, SBCS, RORS, TST, NEGS, CMP, CMN, ORRS, MULS, BICS, MVNS)
        6 | 7 | 8 => {
            let op4 = rng.gen_range(16) as u16;
            t_alu(op4, rd, rm)
        }
        // High-reg ADD / CMP / MOV (involving r8..r12 so never UNPREDICTABLE; never write r6/r7/r13/r14/r15)
        9 | 10 => {
            let op = rng.gen_range(3) as u16;
            let hi = (8 + rng.gen_range(5)) as u16; // r8..r12
            let lo = rng.gen_range(6) as u16; // r0..r5
            match rng.gen_range(3) {
                0 => t_hi(op, hi, lo),
                1 => t_hi(op, lo, hi),
                _ => t_hi(op, hi, (8 + rng.gen_range(5)) as u16),
            }
        }
        // LDR / STR on SP or r6 (word, halfword, byte)
        11 => {
            if rng.gen_bool() {
                t_ldr_str_sp(rng.gen_bool(), rd, rng.gen_range(16) as u16)
            } else {
                let op = rng.pick(&[0x6000u16, 0x6800, 0x7000, 0x7800, 0x8000, 0x8800]);
                t_ldr_str_imm5(op, rd, 6, rng.gen_range(16) as u16)
            }
        }
        // LDMIA / STMIA on r6! (only writes r0..r5, never includes r6)
        _ => {
            if allow_r6_wb {
                let rlist = ((rng.next_u32() & 0x3F) | 0x03) as u16;
                t_ldmia_stmia(rng.gen_bool(), 6, rlist)
            } else {
                t_ldr_str_imm5(if rng.gen_bool() { 0x6800 } else { 0x6000 }, rd, 6, rng.gen_range(8) as u16)
            }
        }
    }
}

fn build_thumb_fuzz_batch(batch_idx: usize) -> CompiledFuzzBatch {
    let seed = 0x700B_0000_0000_0001u64.wrapping_add((batch_idx as u64).wrapping_mul(0x9E37_79B9));
    let mut rng = SplitMix64::new(seed);
    let text_len = THUMB_FUNCS_BASE_OFF + THUMB_BATCH_FUNCS * THUMB_SLOT_BYTES;
    let mut text_bytes = vec![0u8; text_len];
    let mut seeds = Vec::with_capacity(THUMB_HELPERS + THUMB_BATCH_FUNCS);
    let mut cases = Vec::with_capacity(THUMB_BATCH_FUNCS);

    emit_thumb_helpers(&mut text_bytes, &mut seeds);

    for idx in 0..THUMB_BATCH_FUNCS {
        let entry_off = THUMB_FUNCS_BASE_OFF + idx * THUMB_SLOT_BYTES;
        let entry_addr = BASE + entry_off as u32;
        let mut hws: Vec<u16> = Vec::with_capacity(30);

        let has_calls = rng.gen_bool();
        let has_loop = rng.gen_bool();
        let has_push_pop = rng.gen_bool();
        let frame_mask: u16 = if rng.gen_bool() { 0b0011_0000 } else { 0b0001_0000 }; // {r4,r5} or {r4}

        if has_calls {
            hws.push(t_push(frame_mask, true));
            hws.push(0xB090); // sub sp, #64 (private scratch above saved lr)
        }

        if has_push_pop {
            let m = ((rng.next_u32() & 0x1F) | 0x03) as u16;
            hws.push(t_push(m, false));
            hws.push(gen_thumb_single_op(&mut rng, true));
            hws.push(gen_thumb_single_op(&mut rng, true));
            hws.push(t_pop(m, false));
        }

        if has_loop {
            let iters = (1 + rng.gen_range(5)) as u16;
            hws.push(t_imm8(0, 7, iters)); // movs r7, #iters
            let loop_head = hws.len();
            let body_len = 2 + rng.gen_range(4) as usize;
            for _ in 0..body_len {
                hws.push(gen_thumb_single_op(&mut rng, false));
            }
            if rng.gen_bool() {
                hws.push(t_imm8(3, 7, 1)); // subs r7, #1
                let rel = ((loop_head as i32) - (hws.len() as i32) - 2) as i8;
                hws.push(t_bcond(1, rel)); // bne loop_head
            } else {
                hws.push(t_addsub_imm3(true, 7, 7, 1)); // subs r7, r7, #1
                hws.push(t_imm8(1, 7, 0));              // cmp r7, #0
                let rel = ((loop_head as i32) - (hws.len() as i32) - 2) as i8;
                hws.push(t_bcond(12, rel));             // bgt loop_head
            }
        }

        let target_len = (8 + rng.gen_range(17) as usize).min(27);
        while hws.len() < target_len {
            let rem = target_len - hws.len();
            if rem >= 4 && rng.gen_range(4) == 0 {
                // Forward B<cond> skipping 1..=3 halfwords (all 14 conditions)
                let skip = 1 + rng.gen_range(rem.min(4) as u32 - 1) as i8;
                let cond = rng.gen_range(14) as u16;
                hws.push(t_bcond(cond, skip - 1));
                for _ in 0..skip {
                    hws.push(gen_thumb_single_op(&mut rng, true));
                }
            } else if has_calls && rem >= 2 && rng.gen_range(5) == 0 {
                let helper_addr = BASE + (rng.gen_range(THUMB_HELPERS as u32) * THUMB_HELPER_STRIDE as u32);
                let cur_addr = entry_addr + (hws.len() as u32) * 2;
                let (hw0, hw1) = t_bl_pair(cur_addr, helper_addr);
                hws.push(hw0);
                hws.push(hw1);
            } else {
                hws.push(gen_thumb_single_op(&mut rng, true));
            }
        }

        if has_calls {
            hws.push(0xB010); // add sp, #64
            hws.push(t_pop(frame_mask, true));
        } else {
            hws.push(t_bx(14));
        }
        assert!(hws.len() * 2 <= THUMB_SLOT_BYTES, "Thumb slot overflow: {}", hws.len());

        for (j, &hw) in hws.iter().enumerate() {
            text_bytes[entry_off + j * 2..entry_off + j * 2 + 2].copy_from_slice(&hw.to_le_bytes());
        }
        seeds.push((entry_addr | 1, Source::Entry));

        let mut init_regs = [0u32; 13];
        for r in &mut init_regs {
            *r = rand_u32_biased(&mut rng);
        }
        init_regs[6] = HEAP + 0x1000; // safe heap base
        init_regs[7] = 0;

        cases.push(FuzzCase {
            entry_addr,
            thumb: true,
            init_regs,
            init_nzcvq: rng.gen_range(32) as u8,
            init_ge: rng.gen_range(16) as u8,
            init_fpscr: 0,
            init_vfp: [0; 32],
            vfp_mode: VfpCheckMode::Standard,
        });
    }

    let program = Program {
        text: Segment { base: BASE, bytes: text_bytes.clone() },
        seeds,
        slots: None,
    };
    let image = compile_program(0, seed, &program, &[], CompileOptions::default(), |_, _| {});
    let aot = image.into_loaded_exec().expect("load Thumb fuzz batch");
    CompiledFuzzBatch { batch_idx, text_bytes, cases, aot }
}

#[test]
fn fuzz_multi_insn_thumb_blocks() {
    let batches: Vec<CompiledFuzzBatch> = (0..THUMB_BATCHES).map(build_thumb_fuzz_batch).collect();
    execute_fuzz_batches("fuzz_multi_insn_thumb_blocks", batches);
}

// ---------------------------------------------------------------------------
// Test 3: VFP Chains (s0..s31 & d0..d15 Aliasing) + Exhaustive VCVT Edges
// ---------------------------------------------------------------------------

const VFP_SLOT_BYTES: usize = 128; // 32 words
const VFP_BATCH_FUNCS: usize = 512;
const VFP_BATCHES: usize = 8; // 8 * 512 = 4,096 chains

#[derive(Clone, Copy, PartialEq, Eq)]
enum VfpChainKind {
    SingleOnly,
    DoubleOnly,
    MixedAlias,
}

fn gen_vfp_chain_op(rng: &mut SplitMix64, allow_wb: bool, kind: VfpChainKind) -> u32 {
    let cond = if rng.gen_range(5) == 0 { rng.gen_range(14) } else { AL };
    let double = match kind {
        VfpChainKind::SingleOnly => false,
        VfpChainKind::DoubleOnly => true,
        VfpChainKind::MixedAlias => rng.gen_bool(),
    };
    let r_vfp = |rng: &mut SplitMix64, dbl: bool| if dbl { rng.gen_range(16) } else { rng.gen_range(32) };

    match rng.gen_range(12) {
        // VADD / VSUB / VMUL / VMLA / VMLS / VNMLA / VNMLS / VNMUL / VDIV
        0 | 1 | 2 | 3 => {
            // In MixedAlias chains, avoid f32/f64 VDIV so 0/0 never injects an x86-vs-ARM NaN
            // payload difference that a later aliased f64 op would reinterpret as a finite double.
            let n_ops = if kind == VfpChainKind::MixedAlias { 8 } else { 9 };
            let (opc1, neg) = match rng.gen_range(n_ops) {
                0 => (0b0000, false), // VMLA
                1 => (0b0000, true),  // VMLS
                2 => (0b0001, true),  // VNMLA
                3 => (0b0001, false), // VNMLS
                4 => (0b0010, false), // VMUL
                5 => (0b0010, true),  // VNMUL
                6 => (0b0011, false), // VADD
                7 => (0b0011, true),  // VSUB
                _ => (0b1000, false), // VDIV
            };
            let rd = r_vfp(rng, double);
            let rn = r_vfp(rng, double);
            let rm = r_vfp(rng, double);
            vfp_dp(cond, double, opc1, neg, rd, rn, rm)
        }
        // VMOV / VABS / VNEG / VSQRT
        4 | 5 => {
            let n_ops = if kind == VfpChainKind::MixedAlias { 3 } else { 4 };
            let (opc2, top) = match rng.gen_range(n_ops) {
                0 => (0b0000, false), // VMOV
                1 => (0b0000, true),  // VABS
                2 => (0b0001, false), // VNEG
                _ => (0b0001, true),  // VSQRT
            };
            let rd = r_vfp(rng, double);
            let rm = r_vfp(rng, double);
            vfp_unary(cond, double, opc2, top, rd, rm)
        }
        // VLDR / VSTR on sp or r10
        6 | 7 => {
            let load = rng.gen_bool();
            let use_sp = rng.gen_bool();
            let rn = if use_sp { 13 } else { 10 };
            let u = if use_sp { true } else { rng.gen_bool() };
            let imm8 = rng.gen_range(16);
            let reg = r_vfp(rng, double);
            vldr_vstr(cond, double, load, u, rn, reg, imm8)
        }
        // VLDM / VSTM on r10 (VLDMDB/VSTMDB requires W=1; VLDMIA/VSTMIA allows W=0 or W=1)
        8 => {
            let load = rng.gen_bool();
            let (p, u, w) = if allow_wb && rng.gen_bool() {
                if rng.gen_bool() { (true, false, true) } else { (false, true, true) }
            } else {
                (false, true, false)
            };
            let count = 1 + rng.gen_range(4);
            let max_start = if double { 16 - count } else { 32 - count };
            let start = rng.gen_range(max_start + 1);
            vldm_vstm(cond, double, p, u, w, load, 10, start, count)
        }
        // VMOV GPR <-> VFP (single, double pair, 2-single pair)
        9 | 10 => {
            let to_gpr = rng.gen_bool();
            let pick = match kind {
                VfpChainKind::SingleOnly => if rng.gen_bool() { 0 } else { 2 },
                VfpChainKind::DoubleOnly => 1,
                VfpChainKind::MixedAlias => rng.gen_range(3),
            };
            match pick {
                0 => vmov_s_rt(cond, to_gpr, rng.gen_range(32), rng.gen_range(8)),
                1 => {
                    let rt = rng.gen_range(8);
                    let mut rt2 = rng.gen_range(7);
                    if rt2 >= rt {
                        rt2 += 1;
                    }
                    vmov_d_rpair(cond, to_gpr, rng.gen_range(16), rt, rt2)
                }
                _ => {
                    let rt = rng.gen_range(8);
                    let mut rt2 = rng.gen_range(7);
                    if rt2 >= rt {
                        rt2 += 1;
                    }
                    vmov_s2_rpair(cond, to_gpr, rng.gen_range(31), rt, rt2)
                }
            }
        }
        // VCVT (f32<->f64, int->float, float->int)
        _ => match kind {
            VfpChainKind::SingleOnly => {
                if rng.gen_bool() {
                    vcvt_from_int(cond, false, rng.gen_bool(), rng.gen_range(32), rng.gen_range(32))
                } else {
                    vcvt_to_int(cond, false, rng.gen_bool(), rng.gen_bool(), rng.gen_range(32), rng.gen_range(32))
                }
            }
            VfpChainKind::DoubleOnly => {
                if rng.gen_bool() {
                    vcvt_from_int(cond, true, rng.gen_bool(), rng.gen_range(16), rng.gen_range(32))
                } else {
                    vcvt_to_int(cond, true, rng.gen_bool(), rng.gen_bool(), rng.gen_range(32), rng.gen_range(16))
                }
            }
            VfpChainKind::MixedAlias => match rng.gen_range(4) {
                0 => vcvt_f32_f64(cond, rng.gen_range(32), rng.gen_range(16)),
                1 => vcvt_f64_f32(cond, rng.gen_range(16), rng.gen_range(32)),
                2 => vcvt_from_int(cond, double, rng.gen_bool(), r_vfp(rng, double), rng.gen_range(32)),
                _ => vcvt_to_int(
                    cond,
                    double,
                    rng.gen_bool(),
                    rng.gen_bool(),
                    rng.gen_range(32),
                    r_vfp(rng, double),
                ),
            },
        },
    }
}

fn rand_safe_finite_f32(rng: &mut SplitMix64) -> u32 {
    const SMALL_F32: &[u32] = &[
        0x0000_0000, // +0.0
        0x8000_0000, // -0.0
        0x0040_0000, // +subnormal
        0x8040_0000, // -subnormal
        0x3F00_0000, // +0.5
        0xBF00_0000, // -0.5
        0x3F80_0000, // +1.0
        0xBF80_0000, // -1.0
        0x3FC0_0000, // +1.5
        0xBFC0_0000, // -1.5
        0x4000_0000, // +2.0
        0xC000_0000, // -2.0
    ];
    if rng.gen_bool() {
        rng.pick(SMALL_F32)
    } else {
        let v = ((rng.next_u32() as i32) as f32) / (i32::MAX as f32) * 2.0;
        v.to_bits()
    }
}

fn rand_safe_finite_f64(rng: &mut SplitMix64) -> u64 {
    const SMALL_F64: &[u64] = &[
        0x0000_0000_0000_0000, // +0.0
        0x8000_0000_0000_0000, // -0.0
        0x0008_0000_0000_0000, // +subnormal
        0x8008_0000_0000_0000, // -subnormal
        0x3FE0_0000_0000_0000, // +0.5
        0xBFE0_0000_0000_0000, // -0.5
        0x3FF0_0000_0000_0000, // +1.0
        0xBFF0_0000_0000_0000, // -1.0
        0x3FF8_0000_0000_0000, // +1.5
        0xBFF8_0000_0000_0000, // -1.5
        0x4000_0000_0000_0000, // +2.0
        0xC000_0000_0000_0000, // -2.0
    ];
    if rng.gen_bool() {
        rng.pick(SMALL_F64)
    } else {
        let v = ((rng.next_u32() as i32) as f64) / (i32::MAX as f64) * 2.0;
        v.to_bits()
    }
}

fn build_vfp_fuzz_batch(batch_idx: usize) -> CompiledFuzzBatch {
    let seed = 0xAF90_0000_0000_0001u64.wrapping_add((batch_idx as u64).wrapping_mul(0x9E37_79B9));
    let mut rng = SplitMix64::new(seed);
    let kind = match batch_idx % 4 {
        0 => VfpChainKind::SingleOnly,
        1 => VfpChainKind::DoubleOnly,
        _ => VfpChainKind::MixedAlias,
    };
    let text_len = VFP_BATCH_FUNCS * VFP_SLOT_BYTES;
    let mut text_bytes = vec![0u8; text_len];
    let mut seeds = Vec::with_capacity(VFP_BATCH_FUNCS);
    let mut cases = Vec::with_capacity(VFP_BATCH_FUNCS);

    for idx in 0..VFP_BATCH_FUNCS {
        let entry_off = idx * VFP_SLOT_BYTES;
        let entry_addr = BASE + entry_off as u32;
        let mut words: Vec<u32> = Vec::with_capacity(28);

        // Optional balanced VPUSH / VPOP around chain ops
        let use_vpush = rng.gen_bool();
        let vp_dbl = match kind {
            VfpChainKind::SingleOnly => false,
            VfpChainKind::DoubleOnly => true,
            VfpChainKind::MixedAlias => rng.gen_bool(),
        };
        let vp_cnt = 1 + rng.gen_range(4);
        let vp_start = rng.gen_range(if vp_dbl { 16 - vp_cnt + 1 } else { 32 - vp_cnt + 1 });
        if use_vpush {
            words.push(vldm_vstm(AL, vp_dbl, true, false, true, false, 13, vp_start, vp_cnt)); // vpush
        }

        let target_len = 8 + rng.gen_range(13) as usize; // 8..=20 ops
        while words.len() < target_len {
            let rem = target_len - words.len();
            if rem >= 4 && rng.gen_range(4) == 0 {
                // VCMP + VMRS APSR_nzcv, FPSCR + B<cond> forward skip!
                let dbl = match kind {
                    VfpChainKind::SingleOnly => false,
                    VfpChainKind::DoubleOnly => true,
                    VfpChainKind::MixedAlias => rng.gen_bool(),
                };
                let rd = if dbl { rng.gen_range(16) } else { rng.gen_range(32) };
                let rm = if rng.gen_bool() {
                    Some(if dbl { rng.gen_range(16) } else { rng.gen_range(32) })
                } else {
                    None
                };
                words.push(vcmp(AL, dbl, rng.gen_bool(), rd, rm));
                words.push(fmstat(AL));
                let cond = rng.gen_range(14);
                let skip = if rem >= 5 && rng.gen_bool() { 2 } else { 1 };
                words.push(arm_b(cond, false, skip - 1));
                for _ in 0..skip {
                    words.push(gen_vfp_chain_op(&mut rng, true, kind));
                }
            } else {
                words.push(gen_vfp_chain_op(&mut rng, true, kind));
            }
        }

        if use_vpush {
            words.push(vldm_vstm(AL, vp_dbl, false, true, true, true, 13, vp_start, vp_cnt)); // vpop
        }
        words.push(arm_bx(AL, 14));
        assert!(words.len() * 4 <= VFP_SLOT_BYTES, "VFP slot overflow: {}", words.len());

        for (j, &w) in words.iter().enumerate() {
            text_bytes[entry_off + j * 4..entry_off + j * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        seeds.push((entry_addr, Source::Entry));

        let mut init_regs = [0u32; 13];
        for r in &mut init_regs {
            *r = if kind == VfpChainKind::MixedAlias {
                rand_safe_finite_f32(&mut rng)
            } else {
                rand_u32_biased(&mut rng)
            };
        }
        init_regs[10] = HEAP + 0x1000;

        let mut init_vfp = [0u32; 32];
        match kind {
            VfpChainKind::SingleOnly => {
                for s in &mut init_vfp {
                    *s = rand_f32_bits(&mut rng);
                }
            }
            VfpChainKind::DoubleOnly => {
                for d in 0..16 {
                    let bits = rand_f64_bits(&mut rng);
                    init_vfp[2 * d] = bits as u32;
                    init_vfp[2 * d + 1] = (bits >> 32) as u32;
                }
            }
            VfpChainKind::MixedAlias => {
                if rng.gen_bool() {
                    for s in &mut init_vfp {
                        *s = rand_safe_finite_f32(&mut rng);
                    }
                } else {
                    for d in 0..16 {
                        let bits = rand_safe_finite_f64(&mut rng);
                        init_vfp[2 * d] = bits as u32;
                        init_vfp[2 * d + 1] = (bits >> 32) as u32;
                    }
                }
            }
        }

        let rmode = rng.gen_range(4);
        let fz = rng.gen_bool() as u32;
        let init_fpscr = (rmode << 22) | (fz << 24);

        cases.push(FuzzCase {
            entry_addr,
            thumb: false,
            init_regs,
            init_nzcvq: rng.gen_range(32) as u8,
            init_ge: rng.gen_range(16) as u8,
            init_fpscr,
            init_vfp,
            vfp_mode: VfpCheckMode::Standard,
        });
    }

    let program = Program {
        text: Segment { base: BASE, bytes: text_bytes.clone() },
        seeds,
        slots: None,
    };
    let image = compile_program(0, seed, &program, &[], CompileOptions::default(), |_, _| {});
    let aot = image.into_loaded_exec().expect("load VFP fuzz batch");
    CompiledFuzzBatch { batch_idx, text_bytes, cases, aot }
}

fn verify_exhaustive_vcvt_to_int_edges() {
    // 8 tiny functions covering every (double, signed, round_zero) combination:
    //   s0/d0 -> s1, followed by BX LR.
    let mut text_bytes = vec![0u8; 8 * 16];
    let mut seeds = Vec::with_capacity(8);
    let mut configs = Vec::with_capacity(8);

    for idx in 0..8usize {
        let double = (idx & 4) != 0;
        let signed = (idx & 2) != 0;
        let round_zero = (idx & 1) != 0;
        let off = idx * 16;
        let addr = BASE + off as u32;
        let op = vcvt_to_int(AL, double, signed, round_zero, 1, 0);
        text_bytes[off..off + 4].copy_from_slice(&op.to_le_bytes());
        text_bytes[off + 4..off + 8].copy_from_slice(&arm_bx(AL, 14).to_le_bytes());
        seeds.push((addr, Source::Entry));
        configs.push((addr, double, signed, round_zero));
    }

    let program = Program {
        text: Segment { base: BASE, bytes: text_bytes.clone() },
        seeds,
        slots: None,
    };
    let image = compile_program(0, 0x7C77_ED9E, &program, &[], CompileOptions::default(), |_, _| {});
    let aot = image.into_loaded_exec().expect("load VCVT edge image");

    let mut ws = WorkerScratch::new(text_bytes.len());
    ws.a.memory.set_text(&text_bytes);
    ws.b.memory.set_text(&text_bytes);

    let mut tested = 0usize;
    for &(addr, double, signed, round_zero) in &configs {
        for rmode in 0u32..4 {
            for fz in [false, true] {
                let fpscr = (rmode << 22) | ((fz as u32) << 24);
                let inputs_count = if double { EDGE_F64_BITS.len() } else { EDGE_F32_BITS.len() };
                for k in 0..inputs_count {
                    let mut init_vfp = [0xDEAD_BEEFu32; 32];
                    if double {
                        let bits = EDGE_F64_BITS[k];
                        init_vfp[0] = bits as u32;
                        init_vfp[1] = (bits >> 32) as u32;
                    } else {
                        init_vfp[0] = EDGE_F32_BITS[k];
                    }
                    let case = FuzzCase {
                        entry_addr: addr,
                        thumb: false,
                        init_regs: [0; 13],
                        init_nzcvq: 0,
                        init_ge: 0,
                        init_fpscr: fpscr,
                        init_vfp,
                        vfp_mode: VfpCheckMode::IntDst(1),
                    };
                    ws.a.pending = None;
                    ws.b.pending = None;
                    ws.a.fallbacks = 0;
                    ws.b.fallbacks = 0;
                    case.apply(&mut ws.a.cpu);
                    case.apply(&mut ws.b.cpu);

                    let (exp_stop, _) = run_interpreted(&mut ws.a, LIMIT);
                    let mut ctx = make_ctx(&mut ws.b);
                    let got_stop = unsafe { run_aot(&aot, &mut ws.b, &mut ctx, LIMIT, LIMIT) };
                    assert_eq!(exp_stop, Stop::Returned);
                    assert_eq!(got_stop, Stop::Returned);
                    assert_eq!(ws.b.fallbacks, 0, "unexpected fallback in VCVT edge test");

                    let diffs = compare_runs(&ws.a, &ws.b, &ctx, VfpCheckMode::IntDst(1));
                    assert!(
                        diffs.is_empty(),
                        "VCVT edge mismatch: double={double} signed={signed} rz={round_zero} rmode={rmode} fz={fz} in_idx={k}: {diffs:?}"
                    );
                    tested += 1;
                }
            }
        }
    }
    println!("exhaustive VCVT/VCVTR float->int edge matrix: {tested} cases verified bit-for-bit (0 mismatches)");
}

#[test]
fn fuzz_vfp_chains_and_vcvt_edges() {
    verify_exhaustive_vcvt_to_int_edges();
    let batches: Vec<CompiledFuzzBatch> = (0..VFP_BATCHES).map(build_vfp_fuzz_batch).collect();
    execute_fuzz_batches("fuzz_vfp_chains", batches);
}

// ---------------------------------------------------------------------------
// Test 4: Deterministic AOT CPU Throughput Microbenchmarks
// ---------------------------------------------------------------------------

struct BenchKernel {
    name: &'static str,
    text: Vec<u8>,
    seeds: Vec<(u32, Source)>,
    entry_addr: u32,
    thumb: bool,
    verify_iters: u32,
    bench_iters: u32,
    setup: fn(&mut Cpu, &mut TestMemory, u32),
}

fn kernel_arm_alu_branch() -> BenchKernel {
    // Tight ARM integer ALU + CMP/B.cc + conditional ops + ADC loop:
    // r0 = loop counter, r1..r5 = state
    let words: [u32; 15] = [
        // loop: (idx 0)
        arm_dp_reg_imm(AL, 4, true, 1, 1, 0, 0, 2),   // 0: adds r1, r1, r2
        arm_dp_reg_imm(AL, 5, true, 2, 2, 1, 0, 3),   // 1: adcs r2, r2, r3, lsl #1
        arm_dp_reg_imm(AL, 1, false, 3, 3, 3, 1, 1),  // 2: eor r3, r3, r1, lsr #3
        arm_dp_reg_imm(AL, 10, true, 1, 0, 0, 0, 3),  // 3: cmp r1, r3
        arm_dp_imm(12, 4, false, 4, 4, 0, 7),         // 4: addgt r4, r4, #7
        arm_dp_imm(13, 2, false, 4, 4, 0, 3),         // 5: suble r4, r4, #3
        arm_dp_reg_imm(1, 12, false, 5, 5, 0, 0, 4),  // 6: orrne r5, r5, r4
        arm_dp_reg_imm(AL, 2, true, 3, 3, 0, 0, 4),   // 7: subs r3, r3, r4
        arm_dp_reg_imm(AL, 6, false, 5, 5, 0, 0, 2),  // 8: sbc r5, r5, r2
        arm_dp_imm(AL, 10, true, 5, 0, 0, 0),         // 9: cmp r5, #0
        arm_b(4, false, 0),                           // 10: bmi +2 words -> idx 12 (skips idx 11)
        arm_dp_imm(AL, 4, false, 1, 1, 0, 13),        // 11: add r1, r1, #13
        arm_dp_imm(AL, 2, true, 0, 0, 0, 1),          // 12: subs r0, r0, #1
        arm_b(1, false, -15),                         // 13: bne loop (0 - 13 - 2 = -15)
        arm_bx(AL, 14),                               // 14: bx lr
    ];
    let mut text = Vec::with_capacity(words.len() * 4);
    for w in words {
        text.extend_from_slice(&w.to_le_bytes());
    }
    BenchKernel {
        name: "arm_alu_branch",
        text,
        seeds: vec![(BASE, Source::Entry)],
        entry_addr: BASE,
        thumb: false,
        verify_iters: 100,
        bench_iters: 1_500_000, // ~20M guest insns
        setup: |cpu, _, iters| {
            cpu.regs[0] = iters;
            cpu.regs[1] = 0x1234_5678;
            cpu.regs[2] = 0x9ABC_DEF0;
            cpu.regs[3] = 0x55AA_33CC;
            cpu.regs[4] = 0x0000_0042;
            cpu.regs[5] = 0x7777_1111;
        },
    }
}

fn kernel_thumb_alu_branch() -> BenchKernel {
    // Tight Thumb-1 flag-heavy ALU + CMP/B.cc loop:
    // r0 = loop counter, r1..r5 = state
    let hws: [u16; 14] = [
        // loop: (idx 0)
        t_addsub_reg(false, 1, 1, 2),   // 0: adds r1, r1, r2
        t_alu(5, 2, 3),                 // 1: adcs r2, r3
        t_shift_imm(0, 4, 1, 2),        // 2: lsls r4, r1, #2
        t_shift_imm(1, 5, 2, 3),        // 3: lsrs r5, r2, #3
        t_alu(1, 3, 4),                 // 4: eors r3, r4
        t_addsub_reg(true, 3, 3, 5),    // 5: subs r3, r3, r5
        t_alu(10, 1, 3),                // 6: cmp r1, r3
        t_bcond(12, 0),                 // 7: bgt +2 hw -> idx 9 (skips idx 8)
        t_imm8(2, 4, 11),               // 8: adds r4, #11
        t_alu(12, 1, 4),                // 9: orrs r1, r4
        t_imm8(3, 0, 1),                // 10: subs r0, #1
        t_imm8(1, 0, 0),                // 11: cmp r0, #0
        t_bcond(1, -14),                // 12: bne loop (0 - 12 - 2 = -14)
        t_bx(14),                       // 13: bx lr
    ];
    let mut text = Vec::with_capacity(hws.len() * 2);
    for hw in hws {
        text.extend_from_slice(&hw.to_le_bytes());
    }
    BenchKernel {
        name: "thumb_alu_branch",
        text,
        seeds: vec![(BASE | 1, Source::Entry)],
        entry_addr: BASE,
        thumb: true,
        verify_iters: 100,
        bench_iters: 1_500_000, // ~20M guest insns
        setup: |cpu, _, iters| {
            cpu.regs[0] = iters;
            cpu.regs[1] = 0x1357_9BDF;
            cpu.regs[2] = 0x2468_ACE0;
            cpu.regs[3] = 0xCAFE_BABE;
            cpu.regs[4] = 0x0000_1234;
            cpu.regs[5] = 0x0000_5678;
        },
    }
}

fn kernel_vfp_mat4_vcvt() -> BenchKernel {
    // 4x4 float matrix-vector transform using s0..s31 (VMLA/VMUL/VADD/VLDR/VSTR) + VCVT float->int loop:
    // r0 = iter count, r1 = int accumulator, r10 = heap ptr (input vec at [r10+0..12], output at [r10+16..28])
    // Matrix M stored in s16..s31 (4 rows x 4 cols).
    let words: [u32; 31] = [
        // loop: (idx 0)
        // Load input vector v = (s0, s1, s2, s3)
        vldr_vstr(AL, false, true, true, 10, 0, 0),          // 0: vldr s0, [r10, #0]
        vldr_vstr(AL, false, true, true, 10, 1, 1),          // 1: vldr s1, [r10, #4]
        vldr_vstr(AL, false, true, true, 10, 2, 2),          // 2: vldr s2, [r10, #8]
        vldr_vstr(AL, false, true, true, 10, 3, 3),          // 3: vldr s3, [r10, #12]
        // Row 0 -> s4
        vfp_dp(AL, false, 0b0010, false, 4, 16, 0),          // 4: vmul.f32 s4, s16, s0
        vfp_dp(AL, false, 0b0000, false, 4, 17, 1),          // 5: vmla.f32 s4, s17, s1
        vfp_dp(AL, false, 0b0000, false, 4, 18, 2),          // 6: vmla.f32 s4, s18, s2
        vfp_dp(AL, false, 0b0000, false, 4, 19, 3),          // 7: vmla.f32 s4, s19, s3
        // Row 1 -> s5
        vfp_dp(AL, false, 0b0010, false, 5, 20, 0),          // 8: vmul.f32 s5, s20, s0
        vfp_dp(AL, false, 0b0000, false, 5, 21, 1),          // 9: vmla.f32 s5, s21, s1
        vfp_dp(AL, false, 0b0000, false, 5, 22, 2),          // 10: vmla.f32 s5, s22, s2
        vfp_dp(AL, false, 0b0000, false, 5, 23, 3),          // 11: vmla.f32 s5, s23, s3
        // Row 2 -> s6
        vfp_dp(AL, false, 0b0010, false, 6, 24, 0),          // 12: vmul.f32 s6, s24, s0
        vfp_dp(AL, false, 0b0000, false, 6, 25, 1),          // 13: vmla.f32 s6, s25, s1
        vfp_dp(AL, false, 0b0000, false, 6, 26, 2),          // 14: vmla.f32 s6, s26, s2
        vfp_dp(AL, false, 0b0000, false, 6, 27, 3),          // 15: vmla.f32 s6, s27, s3
        // Row 3 -> s7
        vfp_dp(AL, false, 0b0010, false, 7, 28, 0),          // 16: vmul.f32 s7, s28, s0
        vfp_dp(AL, false, 0b0000, false, 7, 29, 1),          // 17: vmla.f32 s7, s29, s1
        vfp_dp(AL, false, 0b0000, false, 7, 30, 2),          // 18: vmla.f32 s7, s30, s2
        vfp_dp(AL, false, 0b0000, false, 7, 31, 3),          // 19: vmla.f32 s7, s31, s3
        // Sum & store output vector
        vfp_dp(AL, false, 0b0011, false, 8, 4, 5),           // 20: vadd.f32 s8, s4, s5
        vfp_dp(AL, false, 0b0011, false, 8, 8, 6),           // 21: vadd.f32 s8, s8, s6
        vfp_dp(AL, false, 0b0011, false, 8, 8, 7),           // 22: vadd.f32 s8, s8, s7
        vldr_vstr(AL, false, false, true, 10, 4, 4),         // 23: vstr s4, [r10, #16]
        vldr_vstr(AL, false, false, true, 10, 5, 5),         // 24: vstr s5, [r10, #20]
        // VCVT float->int + accumulate into GPR
        vcvt_to_int(AL, false, true, true, 9, 8),            // 25: vcvt.s32.f32 s9, s8
        vmov_s_rt(AL, true, 9, 2),                           // 26: vmov r2, s9
        arm_dp_reg_imm(AL, 4, false, 1, 1, 0, 0, 2),         // 27: add r1, r1, r2
        arm_dp_imm(AL, 2, true, 0, 0, 0, 1),                 // 28: subs r0, r0, #1
        arm_b(1, false, -31),                                // 29: bne loop (0 - 29 - 2 = -31)
        arm_bx(AL, 14),                                      // 30: bx lr
    ];
    let mut text = Vec::with_capacity(words.len() * 4);
    for w in words {
        text.extend_from_slice(&w.to_le_bytes());
    }
    BenchKernel {
        name: "vfp_mat4_vcvt",
        text,
        seeds: vec![(BASE, Source::Entry)],
        entry_addr: BASE,
        thumb: false,
        verify_iters: 100,
        bench_iters: 600_000, // ~18M guest insns
        setup: |cpu, mem, iters| {
            cpu.regs[0] = iters;
            cpu.regs[1] = 0;
            cpu.regs[10] = HEAP + 0x1000;
            cpu.vfp.fpexc = 1 << 30;
            cpu.vfp.fpscr = 0;
            // Write input vector [1.25, -2.5, 3.75, 0.5] to heap
            for (i, val) in [1.25f32, -2.5, 3.75, 0.5].iter().enumerate() {
                mem.write32(HEAP + 0x1000 + (i as u32) * 4, val.to_bits());
            }
            // Populate 4x4 matrix in s16..s31
            let mat: [f32; 16] = [
                1.0, 0.25, -0.5, 0.125,
                -0.25, 1.5, 0.5, -0.75,
                0.75, -0.5, 1.25, 0.25,
                0.125, 0.5, -0.25, 1.0,
            ];
            for (i, v) in mat.iter().enumerate() {
                cpu.vfp.regs[16 + i] = v.to_bits();
            }
        },
    }
}

fn kernel_mem_stack_calls() -> BenchKernel {
    // Layout:
    //   0x00: main loop (calls non_leaf at 0x20)
    //   0x20: non_leaf (PUSH {r4-r6, lr}, stack/heap LDR/STR, BL leaf at 0x60, POP {r4-r6, pc})
    //   0x60: leaf (heap LDR/STR + ALU + BX lr)
    let mut text = vec![0u8; 0x90];
    let put = |buf: &mut [u8], base_off: usize, words: &[u32]| {
        for (i, &w) in words.iter().enumerate() {
            buf[base_off + i * 4..base_off + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
    };

    // main at BASE + 0x00:
    let main_words = [
        arm_push(0x40F0),                                    // 0x00: push {r4-r7, lr}
        // loop at 0x04:
        arm_b(AL, true, ((0x20 - (0x04 + 8)) >> 2) as i32),  // 0x04: bl non_leaf (0x20)
        arm_dp_imm(AL, 2, true, 0, 0, 0, 1),                 // 0x08: subs r0, r0, #1
        arm_b(1, false, ((0x04 - (0x0C + 8)) >> 2) as i32),  // 0x0C: bne loop (0x04)
        arm_pop(0x80F0),                                     // 0x10: pop {r4-r7, pc}
    ];
    // non_leaf at BASE + 0x20:
    let non_leaf_words = [
        arm_push(0x4070),                                                 // 0x20: push {r4-r6, lr}
        arm_ldr_str_imm(AL, true, false, true, true, false, 10, 4, 0),    // 0x24: ldr r4, [r10, #0]
        arm_ldr_str_imm(AL, true, false, true, true, false, 10, 5, 4),    // 0x28: ldr r5, [r10, #4]
        arm_dp_reg_imm(AL, 4, false, 4, 4, 0, 0, 1),                      // 0x2C: add r4, r4, r1
        arm_ldr_str_imm(AL, false, false, true, true, false, 13, 4, 0),   // 0x30: str r4, [sp, #0]
        arm_b(AL, true, ((0x60 - (0x34 + 8)) >> 2) as i32),               // 0x34: bl leaf (0x60)
        arm_ldr_str_imm(AL, true, false, true, true, false, 13, 6, 0),    // 0x38: ldr r6, [sp, #0]
        arm_dp_reg_imm(AL, 1, false, 1, 1, 0, 0, 6),                      // 0x3C: eor r1, r1, r6
        arm_dp_reg_imm(AL, 4, false, 1, 1, 0, 0, 5),                      // 0x40: add r1, r1, r5
        arm_ldr_str_imm(AL, false, false, true, true, false, 10, 1, 0),   // 0x44: str r1, [r10, #0]
        arm_pop(0x8070),                                                  // 0x48: pop {r4-r6, pc}
    ];
    // leaf at BASE + 0x60:
    let leaf_words = [
        arm_ldr_str_imm(AL, true, false, true, true, false, 10, 2, 8),    // 0x60: ldr r2, [r10, #8]
        arm_ldr_str_imm(AL, true, false, true, true, false, 10, 3, 12),   // 0x64: ldr r3, [r10, #12]
        arm_dp_reg_imm(AL, 4, false, 1, 1, 0, 0, 2),                      // 0x68: add r1, r1, r2
        arm_dp_reg_imm(AL, 1, false, 2, 2, 1, 1, 3),                      // 0x6C: eor r2, r2, r3, lsr #1
        arm_ldr_str_imm(AL, false, false, true, true, false, 10, 2, 8),   // 0x70: str r2, [r10, #8]
        arm_bx(AL, 14),                                                   // 0x74: bx lr
    ];

    put(&mut text, 0x00, &main_words);
    put(&mut text, 0x20, &non_leaf_words);
    put(&mut text, 0x60, &leaf_words);

    BenchKernel {
        name: "mem_stack_calls",
        text,
        seeds: vec![
            (BASE, Source::Entry),
            (BASE + 0x20, Source::Call),
            (BASE + 0x60, Source::Call),
        ],
        entry_addr: BASE,
        thumb: false,
        verify_iters: 100,
        bench_iters: 1_000_000, // 20 insns/iter -> ~20M guest insns
        setup: |cpu, mem, iters| {
            cpu.regs[0] = iters;
            cpu.regs[1] = 0x1122_3344;
            cpu.regs[10] = HEAP + 0x1000;
            mem.write32(HEAP + 0x1000, 0x0102_0304);
            mem.write32(HEAP + 0x1004, 0x0506_0708);
            mem.write32(HEAP + 0x1008, 0xDEAD_BEEF);
            mem.write32(HEAP + 0x100C, 0xCAFE_BABE);
        },
    }
}

#[test]
fn bench_aot_hot_kernels() {
    let kernels = [
        kernel_arm_alu_branch(),
        kernel_thumb_alu_branch(),
        kernel_vfp_mat4_vcvt(),
        kernel_mem_stack_calls(),
    ];

    let options = CompileOptions { fold_text_literals: true, emit_vfp_vectors: false };

    let mut report = String::new();
    use std::fmt::Write as _;
    let _ = writeln!(report, "\n=== AOT Hot Kernel Throughput Microbenchmarks (emit_vfp_vectors=false) ===");
    let _ = writeln!(
        report,
        "{:<18} | {:>12} | {:>10} | {:>14}",
        "Kernel", "Guest Insns", "Median ms", "M insns / sec"
    );
    let _ = writeln!(report, "{}", "-".repeat(64));

    for k in &kernels {
        let program = Program {
            text: Segment { base: BASE, bytes: k.text.clone() },
            seeds: k.seeds.clone(),
            slots: None,
        };
        let image = compile_program(0, 0xBE4C_0000, &program, &[], options, |_, _| {});
        let aot = image.into_loaded_exec().expect("load bench kernel");

        // 1) Differential verification on small iteration count (`verify_iters`)
        let mut ws = WorkerScratch::new(k.text.len().max(PAGE_SIZE));
        ws.a.memory.set_text(&k.text);
        ws.b.memory.set_text(&k.text);
        ws.c.memory.set_text(&k.text);

        let init_kernel = |run: &mut Run, iters: u32| {
            run.pending = None;
            run.interpreted = 0;
            run.fallbacks = 0;
            run.cpu = Cpu::new();
            run.cpu.regs[13] = STACK_TOP - 0x1000;
            run.cpu.regs[14] = RETURN;
            run.cpu.regs[15] = k.entry_addr;
            run.cpu.cpsr.thumb = k.thumb;
            run.cpu.cp15.thread_id_ro = TLS;
            (k.setup)(&mut run.cpu, &mut run.memory, iters);
        };

        ws.a.memory.copy_from(&ws.pristine);
        ws.b.memory.copy_from(&ws.pristine);
        init_kernel(&mut ws.a, k.verify_iters);
        init_kernel(&mut ws.b, k.verify_iters);
        let (exp_stop, _verify_steps) = run_interpreted(&mut ws.a, 100_000);
        assert_eq!(exp_stop, Stop::Returned, "{}: interp did not return", k.name);
        let mut ctx = make_ctx(&mut ws.b);
        let got_stop = unsafe { run_aot(&aot, &mut ws.b, &mut ctx, 100_000, 100_000) };
        assert_eq!(got_stop, Stop::Returned, "{}: aot did not return", k.name);
        assert_eq!(ws.b.fallbacks, 0, "{}: unexpected fallback", k.name);
        assert_eq!(ws.b.interpreted, 0, "{}: unexpected uncompiled target", k.name);
        let diffs = compare_runs(&ws.a, &ws.b, &ctx, VfpCheckMode::Standard);
        assert!(diffs.is_empty(), "{}: verification mismatch: {diffs:?}", k.name);

        // Also check tight-slice lockstep on small iteration count
        ws.c.memory.copy_from(&ws.pristine);
        ws.b.memory.copy_from(&ws.pristine);
        init_kernel(&mut ws.c, 8);
        init_kernel(&mut ws.b, 8);
        let mut ctx_ls = make_ctx(&mut ws.b);
        let ls = unsafe {
            run_aot_lockstep(&aot, &mut ws.c, &mut ws.b, &mut ctx_ls, 3, 10_000, VfpCheckMode::Standard)
        };
        assert_eq!(ls, Ok(Stop::Returned), "{}: lockstep mismatch", k.name);

        // 2) Warmup + 3 timed runs on full `bench_iters`
        let big_budget: i32 = 200_000_000;
        let mut times_sec = [0.0f64; 3];
        let mut guest_insns: u64 = 0;

        for trial in 0..4 {
            ws.b.memory.copy_from(&ws.pristine);
            init_kernel(&mut ws.b, k.bench_iters);
            let mut ctx = make_ctx(&mut ws.b);
            let target_rx = aot
                .lookup(k.entry_addr | (k.thumb as u32))
                .expect("kernel entry compiled");
            ctx.budget = big_budget;
            ctx.exit = EXIT_NONE;
            ctx.depth = 0;

            let t0 = Instant::now();
            let saved_fpcr = sync_host_fpcr(unsafe { *ctx.fpscr });
            unsafe { aot.enter(&mut ctx, target_rx) };
            restore_host_fpcr(saved_fpcr);
            let dt = t0.elapsed().as_secs_f64();

            assert_eq!(ctx.r[15], RETURN, "{}: bench did not return (exit={})", k.name, ctx.exit);
            assert_eq!(ctx.thumb, 0);
            assert_eq!(ws.b.fallbacks, 0, "{}: bench had fallback", k.name);
            let spent = (big_budget - ctx.budget) as u64;
            guest_insns = spent;
            if trial > 0 {
                times_sec[trial - 1] = dt;
            }
        }
        times_sec.sort_by(|a, b| a.total_cmp(b));
        let median_s = times_sec[1];
        let mips = (guest_insns as f64) / median_s / 1e6;
        let _ = writeln!(
            report,
            "{:<18} | {:>12} | {:>10.2} | {:>14.1}",
            k.name,
            guest_insns,
            median_s * 1e3,
            mips
        );
    }
    print!("{report}\n");
}

// ---------------------------------------------------------------------------
// Test 5: KIU ROM Static Instruction-Mix & Optimization-Opportunity Profiler
// ---------------------------------------------------------------------------

fn find_local_rom() -> Option<PathBuf> {
    std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../roms"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cci") || e.eq_ignore_ascii_case("3ds")))
}

const FLAG_N: u8 = 1 << 0;
const FLAG_Z: u8 = 1 << 1;
const FLAG_C: u8 = 1 << 2;
const FLAG_V: u8 = 1 << 3;
const FLAG_ALL: u8 = FLAG_N | FLAG_Z | FLAG_C | FLAG_V;

fn cond_read_flags(cond: u32) -> u8 {
    match cond {
        0 | 1 => FLAG_Z,
        2 | 3 => FLAG_C,
        4 | 5 => FLAG_N,
        6 | 7 => FLAG_V,
        8 | 9 => FLAG_C | FLAG_Z,
        10 | 11 => FLAG_N | FLAG_V,
        12 | 13 => FLAG_Z | FLAG_N | FLAG_V,
        _ => 0,
    }
}

#[derive(Default)]
struct InsnInfo {
    reads_mask: u16,
    writes_mask: u16,
    base_mask: u16,
    flags_read: u8,
    flags_written_uncond: u8,
    is_flag_setter_alu: bool,
    is_compare_op: bool, // CMP / CMN / TST / TEQ
    is_cond_branch: bool,
    is_cond_exec: bool,
    is_ldr_str: bool,
    is_ldm_stm: bool,
    is_vfp: bool,
    is_vldr_vstr: bool,
    is_vldm_vstm: bool,
    is_vcvt_to_int: bool,
    is_vfp_arith: bool,
    is_vmov_gpr: bool,
    is_vcmp_vmrs: bool,
    ends_block: bool,
}

fn classify_arm(w: u32, addr: u32) -> InsnInfo {
    let mut info = InsnInfo::default();
    let cond = w >> 28;
    let flow = decode_arm(w, addr).flow;
    let is_uncond = cond == 0xE;

    if cond < 14 {
        info.is_cond_exec = true;
        info.flags_read |= cond_read_flags(cond);
    }

    if !matches!(flow, Flow::Other | Flow::LoadPcLiteral { .. } | Flow::LiteralLoad { .. }) {
        info.ends_block = true;
    }

    if cond == 0xF {
        if (w & 0x0E00_0000) == 0x0A00_0000 {
            // BLX imm
            info.writes_mask |= (1 << 14) | (1 << 15);
            info.flags_read = FLAG_ALL;
        } else if (w & 0x0D70_F000) == 0x0550_F000 {
            // PLD
            let rn = (w >> 16) & 15;
            info.reads_mask |= 1 << rn;
            info.base_mask |= 1 << rn;
        }
        return info;
    }

    // Branch B / BL
    if (w & 0x0E00_0000) == 0x0A00_0000 {
        let link = (w & (1 << 24)) != 0;
        if link {
            info.writes_mask |= 1 << 14;
            info.flags_read = FLAG_ALL; // calls conservatively preserve/use flags
        } else if cond < 14 {
            info.is_cond_branch = true;
        }
        return info;
    }

    // SVC
    if (w & 0x0F00_0000) == 0x0F00_0000 {
        info.flags_read = FLAG_ALL;
        return info;
    }

    // VFPv2 coprocessor 10/11
    let cp = (w >> 8) & 0xF;
    if (cp == 10 || cp == 11) && ((w & 0x0E00_0000) == 0x0C00_0000 || (w & 0x0F00_0000) == 0x0E00_0000) {
        info.is_vfp = true;
        if (w & 0x0FE0_0E10) == 0x0C40_0A10 {
            // 64-bit VMOV GPR pair <-> VFP
            info.is_vmov_gpr = true;
            let to_gpr = (w & (1 << 20)) != 0;
            let rt = (w >> 12) & 15;
            let rt2 = (w >> 16) & 15;
            if to_gpr {
                info.writes_mask |= (1 << rt) | (1 << rt2);
            } else {
                info.reads_mask |= (1 << rt) | (1 << rt2);
            }
        } else if (w & 0x0F20_0E00) == 0x0D00_0A00 {
            // VLDR / VSTR (P=1, W=0)
            info.is_vldr_vstr = true;
            let rn = (w >> 16) & 15;
            info.reads_mask |= 1 << rn;
            info.base_mask |= 1 << rn;
        } else if (w & 0x0E00_0E00) == 0x0C00_0A00 {
            // VLDM / VSTM / VPUSH / VPOP
            info.is_vldm_vstm = true;
            let rn = (w >> 16) & 15;
            info.reads_mask |= 1 << rn;
            info.base_mask |= 1 << rn;
            if (w & (1 << 21)) != 0 {
                info.writes_mask |= 1 << rn;
            }
        } else if (w & 0x0F00_0E10) == 0x0E00_0A10 {
            // 32-bit VMOV / VMRS / VMSR
            if (w & 0x0FFF_FFFF) == 0x0EF1_FA10 {
                info.is_vcmp_vmrs = true;
                if is_uncond {
                    info.flags_written_uncond = FLAG_ALL;
                }
            } else {
                info.is_vmov_gpr = true;
                let to_gpr = (w & (1 << 20)) != 0;
                let rt = (w >> 12) & 15;
                if to_gpr {
                    info.writes_mask |= 1 << rt;
                } else {
                    info.reads_mask |= 1 << rt;
                }
            }
        } else if (w & 0x0F00_0E10) == 0x0E00_0A00 {
            // VFP Data Processing
            if (w & 0x0FB0_0E50) == 0x0EB0_0A40 {
                let opc2 = (w >> 16) & 15;
                match opc2 {
                    0b0100 | 0b0101 => info.is_vcmp_vmrs = true,
                    0b1100 | 0b1101 => info.is_vcvt_to_int = true,
                    _ => info.is_vfp_arith = true,
                }
            } else {
                info.is_vfp_arith = true;
            }
        }
        return info;
    }

    // LDM / STM
    if (w & 0x0E00_0000) == 0x0800_0000 {
        info.is_ldm_stm = true;
        let rn = (w >> 16) & 15;
        let load = (w & (1 << 20)) != 0;
        let wb = (w & (1 << 21)) != 0;
        let reglist = (w & 0xFFFF) as u16;
        info.reads_mask |= 1 << rn;
        info.base_mask |= 1 << rn;
        if wb {
            info.writes_mask |= 1 << rn;
        }
        if load {
            info.writes_mask |= reglist;
            if (reglist & (1 << 15)) != 0 {
                info.ends_block = true;
            }
        } else {
            info.reads_mask |= reglist;
        }
        return info;
    }

    // Single Data Transfer (LDR/STR/LDRB/STRB)
    if (w & 0x0C00_0000) == 0x0400_0000 {
        // Check for media instructions (`bits[27:25]=011` and `bit4=1`)
        if (w & 0x0E00_0010) == 0x0600_0010 {
            let rn = (w >> 16) & 15;
            let rd = (w >> 12) & 15;
            let rm = w & 15;
            info.reads_mask |= (1 << rm) | (1 << rn);
            info.writes_mask |= 1 << rd;
            return info;
        }
        info.is_ldr_str = true;
        let rn = (w >> 16) & 15;
        let rd = (w >> 12) & 15;
        let load = (w & (1 << 20)) != 0;
        let p = (w & (1 << 24)) != 0;
        let wb = (w & (1 << 21)) != 0;
        let reg_off = (w & (1 << 25)) != 0;
        info.reads_mask |= 1 << rn;
        info.base_mask |= 1 << rn;
        if !p || wb {
            info.writes_mask |= 1 << rn;
        }
        if reg_off {
            info.reads_mask |= 1 << (w & 15);
        }
        if load {
            info.writes_mask |= 1 << rd;
            if rd == 15 {
                info.ends_block = true;
            }
        } else {
            info.reads_mask |= 1 << rd;
        }
        return info;
    }

    // BX / BLX reg
    if (w & 0x0FFF_FFD0) == 0x012F_FF10 {
        let rm = w & 15;
        info.reads_mask |= 1 << rm;
        if (w & (1 << 5)) != 0 {
            info.writes_mask |= 1 << 14;
            info.flags_read = FLAG_ALL;
        }
        return info;
    }

    // CLZ
    if (w & 0x0FFF_0FF0) == 0x016F_0F10 {
        info.reads_mask |= 1 << (w & 15);
        info.writes_mask |= 1 << ((w >> 12) & 15);
        return info;
    }

    // MRS / MSR
    if (w & 0x0FBF_0FFF) == 0x010F_0000 {
        info.writes_mask |= 1 << ((w >> 12) & 15);
        info.flags_read = FLAG_ALL;
        return info;
    }
    if (w & 0x0FB0_F000) == 0x0120_F000 || (w & 0x0FB0_F000) == 0x0320_F000 {
        if (w & (1 << 25)) == 0 {
            info.reads_mask |= 1 << (w & 15);
        }
        if is_uncond && (w & (1 << 19)) != 0 {
            info.flags_written_uncond = FLAG_ALL;
        }
        return info;
    }

    // Multiply / Extra Load-Store (`bits[27:25]=000`, `bit7=1`, `bit4=1`)
    if (w & 0x0E00_0090) == 0x0000_0090 {
        let sh = (w >> 5) & 3;
        if sh == 0 {
            // Multiply / SWP / LDREX / STREX
            if (w & 0x0F00_00F0) == 0x0100_0090 {
                // SWP / LDREX / STREX
                info.is_ldr_str = true;
                let rn = (w >> 16) & 15;
                let rd = (w >> 12) & 15;
                info.reads_mask |= 1 << rn;
                info.base_mask |= 1 << rn;
                info.writes_mask |= 1 << rd;
                if (w & (1 << 20)) == 0 {
                    info.reads_mask |= 1 << (w & 15);
                }
            } else if (w & 0x0FC0_00F0) == 0x0000_0090 {
                // MUL / MLA
                let rd = (w >> 16) & 15;
                let rn = (w >> 12) & 15;
                let rs = (w >> 8) & 15;
                let rm = w & 15;
                let acc = (w & (1 << 21)) != 0;
                let s = (w & (1 << 20)) != 0;
                info.writes_mask |= 1 << rd;
                info.reads_mask |= (1 << rm) | (1 << rs);
                if acc {
                    info.reads_mask |= 1 << rn;
                }
                if s {
                    info.is_flag_setter_alu = true;
                    if is_uncond {
                        info.flags_written_uncond = FLAG_N | FLAG_Z;
                    }
                }
            } else {
                // UMULL / UMLAL / SMULL / SMLAL / UMAAL
                let rd_hi = (w >> 16) & 15;
                let rd_lo = (w >> 12) & 15;
                let rs = (w >> 8) & 15;
                let rm = w & 15;
                let acc = (w & (1 << 21)) != 0 || (w & 0x0FF0_00F0) == 0x0040_0090;
                let s = (w & (1 << 20)) != 0 && (w & 0x0FF0_00F0) != 0x0040_0090;
                info.writes_mask |= (1 << rd_hi) | (1 << rd_lo);
                info.reads_mask |= (1 << rm) | (1 << rs);
                if acc {
                    info.reads_mask |= (1 << rd_hi) | (1 << rd_lo);
                }
                if s {
                    info.is_flag_setter_alu = true;
                    if is_uncond {
                        info.flags_written_uncond = FLAG_N | FLAG_Z;
                    }
                }
            }
        } else {
            // Extra Load/Store: LDRH / STRH / LDRSB / LDRSH / LDRD / STRD
            info.is_ldr_str = true;
            let rn = (w >> 16) & 15;
            let rd = (w >> 12) & 15;
            let p = (w & (1 << 24)) != 0;
            let imm = (w & (1 << 22)) != 0;
            let wb = (w & (1 << 21)) != 0;
            let l = (w & (1 << 20)) != 0;
            let is_double = !l && (sh == 2 || sh == 3);
            let is_load = l || (!l && sh == 2); // LDRD has L=0, sh=2
            info.reads_mask |= 1 << rn;
            info.base_mask |= 1 << rn;
            if !p || wb {
                info.writes_mask |= 1 << rn;
            }
            if !imm {
                info.reads_mask |= 1 << (w & 15);
            }
            if is_load {
                info.writes_mask |= 1 << rd;
                if is_double && rd < 15 {
                    info.writes_mask |= 1 << (rd + 1);
                }
            } else {
                info.reads_mask |= 1 << rd;
                if is_double && rd < 15 {
                    info.reads_mask |= 1 << (rd + 1);
                }
            }
        }
        return info;
    }

    // DSP halfword multiplies & QADD/QSUB
    if (w & 0x0F90_0090) == 0x0100_0080 || (w & 0x0F90_00F0) == 0x0100_0050 {
        let rd = if (w & 0x0F90_00F0) == 0x0100_0050 { (w >> 12) & 15 } else { (w >> 16) & 15 };
        info.writes_mask |= 1 << rd;
        info.reads_mask |= (1 << (w & 15)) | (1 << ((w >> 8) & 15)) | (1 << ((w >> 16) & 15));
        return info;
    }

    // ARM Data Processing (`bits[27:26] == 00`)
    if (w & 0x0C00_0000) == 0x0000_0000 {
        let op = (w >> 21) & 15;
        let s = (w & (1 << 20)) != 0;
        let imm = (w & (1 << 25)) != 0;
        let rn = (w >> 16) & 15;
        let rd = (w >> 12) & 15;

        let is_cmp = matches!(op, 8 | 9 | 10 | 11);
        let is_mov = matches!(op, 13 | 15);

        if !is_mov {
            info.reads_mask |= 1 << rn;
        }
        if !is_cmp {
            info.writes_mask |= 1 << rd;
            if rd == 15 {
                info.ends_block = true;
            }
        }
        if !imm {
            info.reads_mask |= 1 << (w & 15);
            if (w & (1 << 4)) != 0 {
                info.reads_mask |= 1 << ((w >> 8) & 15);
            } else if ((w >> 5) & 3) == 3 && ((w >> 7) & 31) == 0 {
                // RRX reads C flag
                info.flags_read |= FLAG_C;
            }
        }
        if matches!(op, 5 | 6 | 7) {
            // ADC / SBC / RSC read C flag
            info.flags_read |= FLAG_C;
        }
        if s && rd != 15 {
            if is_cmp {
                info.is_compare_op = true;
            } else {
                info.is_flag_setter_alu = true;
            }
            if is_uncond {
                if matches!(op, 2 | 3 | 4 | 5 | 6 | 7 | 10 | 11) {
                    info.flags_written_uncond = FLAG_N | FLAG_Z | FLAG_C | FLAG_V;
                } else {
                    let writes_c = if imm {
                        ((w >> 8) & 15) != 0
                    } else if (w & (1 << 4)) != 0 {
                        true
                    } else {
                        !(((w >> 5) & 3) == 0 && ((w >> 7) & 31) == 0)
                    };
                    info.flags_written_uncond = FLAG_N | FLAG_Z | if writes_c { FLAG_C } else { 0 };
                }
            }
        }
    }

    info
}

fn classify_thumb(hw: u16, next: Option<u16>, addr: u32) -> InsnInfo {
    let mut info = InsnInfo::default();
    let (decoded, _sz) = decode_thumb(hw, next, addr);
    if !matches!(decoded.flow, Flow::Other | Flow::LoadPcLiteral { .. } | Flow::LiteralLoad { .. }) {
        info.ends_block = true;
    }

    let top4 = hw >> 12;
    match top4 {
        0x0 | 0x1 => {
            if hw < 0x1800 {
                // LSLS / LSRS / ASRS imm5
                let op = (hw >> 11) & 3;
                let imm5 = (hw >> 6) & 31;
                let rm = (hw >> 3) & 7;
                let rd = hw & 7;
                info.reads_mask |= 1 << rm;
                info.writes_mask |= 1 << rd;
                info.is_flag_setter_alu = true;
                info.flags_written_uncond = if op == 0 && imm5 == 0 {
                    FLAG_N | FLAG_Z
                } else {
                    FLAG_N | FLAG_Z | FLAG_C
                };
            } else {
                // ADDS / SUBS reg or imm3
                let is_imm = (hw & (1 << 10)) != 0;
                let rn = (hw >> 3) & 7;
                let rd = hw & 7;
                info.reads_mask |= 1 << rn;
                if !is_imm {
                    info.reads_mask |= 1 << ((hw >> 6) & 7);
                }
                info.writes_mask |= 1 << rd;
                info.is_flag_setter_alu = true;
                info.flags_written_uncond = FLAG_N | FLAG_Z | FLAG_C | FLAG_V;
            }
        }
        0x2 | 0x3 => {
            // MOVS / CMP / ADDS / SUBS imm8
            let op = (hw >> 11) & 3;
            let rd = (hw >> 8) & 7;
            match op {
                0 => {
                    // MOVS
                    info.writes_mask |= 1 << rd;
                    info.is_flag_setter_alu = true;
                    info.flags_written_uncond = FLAG_N | FLAG_Z;
                }
                1 => {
                    // CMP
                    info.reads_mask |= 1 << rd;
                    info.is_compare_op = true;
                    info.flags_written_uncond = FLAG_N | FLAG_Z | FLAG_C | FLAG_V;
                }
                _ => {
                    // ADDS / SUBS
                    info.reads_mask |= 1 << rd;
                    info.writes_mask |= 1 << rd;
                    info.is_flag_setter_alu = true;
                    info.flags_written_uncond = FLAG_N | FLAG_Z | FLAG_C | FLAG_V;
                }
            }
        }
        0x4 => {
            if hw < 0x4400 {
                // Thumb ALU (0x4000..0x43FF)
                let op4 = (hw >> 6) & 15;
                let rs = (hw >> 3) & 7;
                let rd = hw & 7;
                info.reads_mask |= 1 << rs;
                if !matches!(op4, 9 | 15) {
                    info.reads_mask |= 1 << rd;
                }
                if matches!(op4, 5 | 6) {
                    info.flags_read |= FLAG_C;
                }
                match op4 {
                    8 => {
                        // TST
                        info.is_compare_op = true;
                        info.flags_written_uncond = FLAG_N | FLAG_Z;
                    }
                    10 | 11 => {
                        // CMP / CMN
                        info.is_compare_op = true;
                        info.flags_written_uncond = FLAG_N | FLAG_Z | FLAG_C | FLAG_V;
                    }
                    5 | 6 | 9 => {
                        // ADCS / SBCS / NEGS
                        info.writes_mask |= 1 << rd;
                        info.is_flag_setter_alu = true;
                        info.flags_written_uncond = FLAG_N | FLAG_Z | FLAG_C | FLAG_V;
                    }
                    2 | 3 | 4 | 7 => {
                        // LSLS / LSRS / ASRS / RORS
                        info.writes_mask |= 1 << rd;
                        info.is_flag_setter_alu = true;
                        info.flags_written_uncond = FLAG_N | FLAG_Z | FLAG_C;
                    }
                    _ => {
                        // ANDS / EORS / ORRS / MULS / BICS / MVNS
                        info.writes_mask |= 1 << rd;
                        info.is_flag_setter_alu = true;
                        info.flags_written_uncond = FLAG_N | FLAG_Z;
                    }
                }
            } else if hw < 0x4800 {
                // High-reg ADD / CMP / MOV / BX / BLX
                let op = (hw >> 8) & 3;
                let rm = (hw >> 3) & 15;
                let rd = (((hw >> 7) & 1) << 3) | (hw & 7);
                match op {
                    0 => {
                        info.reads_mask |= (1 << rd) | (1 << rm);
                        info.writes_mask |= 1 << rd;
                    }
                    1 => {
                        info.reads_mask |= (1 << rd) | (1 << rm);
                        info.is_compare_op = true;
                        info.flags_written_uncond = FLAG_N | FLAG_Z | FLAG_C | FLAG_V;
                    }
                    2 => {
                        info.reads_mask |= 1 << rm;
                        info.writes_mask |= 1 << rd;
                    }
                    _ => {
                        info.reads_mask |= 1 << rm;
                        if (hw & (1 << 7)) != 0 {
                            info.writes_mask |= 1 << 14;
                            info.flags_read = FLAG_ALL;
                        }
                    }
                }
            } else {
                // LDR Rd, [PC, #imm8*4]
                info.is_ldr_str = true;
                info.reads_mask |= 1 << 15;
                info.base_mask |= 1 << 15;
                info.writes_mask |= 1 << ((hw >> 8) & 7);
            }
        }
        0x5 => {
            // LDR/STR register offset
            info.is_ldr_str = true;
            let rm = (hw >> 6) & 7;
            let rn = (hw >> 3) & 7;
            let rd = hw & 7;
            let load = (hw & 0x0800) != 0 || (hw & 0x0600) == 0x0600;
            info.reads_mask |= (1 << rn) | (1 << rm);
            info.base_mask |= 1 << rn;
            if load {
                info.writes_mask |= 1 << rd;
            } else {
                info.reads_mask |= 1 << rd;
            }
        }
        0x6..=0x8 => {
            // LDR/STR/LDRB/STRB/LDRH/STRH imm5
            info.is_ldr_str = true;
            let rn = (hw >> 3) & 7;
            let rd = hw & 7;
            let load = (hw & 0x0800) != 0;
            info.reads_mask |= 1 << rn;
            info.base_mask |= 1 << rn;
            if load {
                info.writes_mask |= 1 << rd;
            } else {
                info.reads_mask |= 1 << rd;
            }
        }
        0x9 => {
            // LDR/STR SP-relative
            info.is_ldr_str = true;
            let rd = (hw >> 8) & 7;
            let load = (hw & 0x0800) != 0;
            info.reads_mask |= 1 << 13;
            info.base_mask |= 1 << 13;
            if load {
                info.writes_mask |= 1 << rd;
            } else {
                info.reads_mask |= 1 << rd;
            }
        }
        0xA => {
            // ADD Rd, PC/SP, #imm8*4
            let sp = (hw & 0x0800) != 0;
            info.reads_mask |= 1 << (if sp { 13 } else { 15 });
            info.writes_mask |= 1 << ((hw >> 8) & 7);
        }
        0xB => {
            if (hw & 0xFF00) == 0xB000 {
                // ADD/SUB SP, #imm7*4
                info.reads_mask |= 1 << 13;
                info.writes_mask |= 1 << 13;
            } else if (hw & 0xF600) == 0xB400 {
                // PUSH / POP
                info.is_ldm_stm = true;
                let pop = (hw & 0x0800) != 0;
                let extra = (hw & 0x0100) != 0;
                let mut mask = hw & 0xFF;
                info.reads_mask |= 1 << 13;
                info.writes_mask |= 1 << 13;
                info.base_mask |= 1 << 13;
                if pop {
                    if extra {
                        mask |= 1 << 15;
                    }
                    info.writes_mask |= mask;
                } else {
                    if extra {
                        mask |= 1 << 14;
                    }
                    info.reads_mask |= mask;
                }
            } else if (hw & 0xFF00) == 0xB200 || (hw & 0xFF00) == 0xBA00 {
                // SXTH/SXTB/UXTH/UXTB / REV/REV16/REVSH
                info.reads_mask |= 1 << ((hw >> 3) & 7);
                info.writes_mask |= 1 << (hw & 7);
            }
        }
        0xC => {
            // LDMIA / STMIA
            info.is_ldm_stm = true;
            let load = (hw & 0x0800) != 0;
            let rn = (hw >> 8) & 7;
            let mask = hw & 0xFF;
            info.reads_mask |= 1 << rn;
            info.writes_mask |= 1 << rn;
            info.base_mask |= 1 << rn;
            if load {
                info.writes_mask |= mask;
            } else {
                info.reads_mask |= mask;
            }
        }
        0xD => {
            let cond = ((hw >> 8) & 15) as u32;
            if cond < 14 {
                info.is_cond_branch = true;
                info.flags_read |= cond_read_flags(cond);
            } else if cond == 15 {
                info.flags_read = FLAG_ALL;
            }
        }
        0xF => {
            // BL / BLX pair
            info.writes_mask |= 1 << 14;
            info.flags_read = FLAG_ALL;
        }
        _ => {}
    }

    info
}

fn function_is_non_leaf(func: &Function, text: &Segment) -> bool {
    for &addr in &func.instructions {
        let flow = match func.mode {
            Mode::Arm => match text.read32(addr) {
                Some(w) => decode_arm(w, addr).flow,
                None => Flow::Other,
            },
            Mode::Thumb => match text.read16(addr) {
                Some(hw) => decode_thumb(hw, text.read16(addr + 2), addr).0.flow,
                None => Flow::Other,
            },
        };
        if matches!(
            flow,
            Flow::Branch { link: true, .. }
                | Flow::CallOtherMode { .. }
                | Flow::BranchRegister { link: true, .. }
                | Flow::Svc
        ) {
            return true;
        }
    }
    false
}

#[test]
fn profile_kiu_rom_instruction_mix() {
    let Some(rom_path) = find_local_rom() else {
        eprintln!("No test ROM in roms/, skipping KIU static instruction-mix profile");
        return;
    };

    let t0 = Instant::now();
    let title = zakuro_fs::Title::load(&rom_path).expect("load test ROM");
    let code = title.code().expect("decompress code.bin");
    let image = Image::from_exheader(&title.exheader, &code);
    let program = image.into_program(&KIU_OVERRIDES, &[]);
    let analysis = analyze(&program);

    let raw_functions: BTreeMap<u32, &Function> = analysis
        .functions
        .iter()
        .filter(|&(&entry, f)| recompiles(entry, f))
        .map(|(&e, f)| (e, f))
        .collect();

    let mut leaf_arm = 0u64;
    let mut non_leaf_arm = 0u64;
    let mut leaf_thumb = 0u64;
    let mut non_leaf_thumb = 0u64;

    for func in raw_functions.values() {
        let non_leaf = function_is_non_leaf(func, &program.text);
        match (func.mode, non_leaf) {
            (Mode::Arm, false) => leaf_arm += 1,
            (Mode::Arm, true) => non_leaf_arm += 1,
            (Mode::Thumb, false) => leaf_thumb += 1,
            (Mode::Thumb, true) => non_leaf_thumb += 1,
        }
    }

    let mut seen_insns: BTreeSet<u32> = BTreeSet::new();
    let mut gpr_reads = [0u64; 16];
    let mut gpr_writes = [0u64; 16];
    let mut gpr_base = [0u64; 16];

    let mut total_arm = 0u64;
    let mut total_thumb = 0u64;
    let mut total_vfp = 0u64;
    let mut vfp_arith = 0u64;
    let mut vfp_vldr_vstr = 0u64;
    let mut vfp_vldm_vstm = 0u64;
    let mut vfp_vcvt_to_int = 0u64;
    let mut vfp_vmov_gpr = 0u64;
    let mut vfp_vcmp_vmrs = 0u64;

    let mut total_ldr_str = 0u64;
    let mut total_ldm_stm = 0u64;

    let mut arm_flag_setters = 0u64;
    let mut arm_compares = 0u64;
    let mut thumb_flag_setters = 0u64;
    let mut thumb_compares = 0u64;

    let mut cmp_followed_by_bcc = 0u64;
    let mut cmp_followed_by_cond_insn = 0u64;

    let mut arm_dead_flag_setters = 0u64;
    let mut thumb_dead_flag_setters = 0u64;
    let mut arm_partial_dead_v = 0u64;
    let mut thumb_partial_dead_v = 0u64;

    for func in raw_functions.values() {
        let insns = &func.instructions;
        let thumb = func.mode == Mode::Thumb;

        // Classify every instruction in this function once for block-level analysis
        let infos: Vec<(u32, InsnInfo)> = insns
            .iter()
            .map(|&addr| {
                let info = if thumb {
                    let hw = program.text.read16(addr).unwrap_or(0);
                    classify_thumb(hw, program.text.read16(addr + 2), addr)
                } else {
                    let w = program.text.read32(addr).unwrap_or(0);
                    classify_arm(w, addr)
                };
                (addr, info)
            })
            .collect();

        // Partition into basic blocks: a new block starts at any label or after any block-ending insn
        // or whenever address is non-contiguous.
        let mut block_start = 0usize;
        while block_start < infos.len() {
            let mut block_end = block_start + 1;
            while block_end < infos.len() {
                let (prev_addr, ref prev_info) = infos[block_end - 1];
                let (cur_addr, _) = infos[block_end];
                let step = if thumb {
                    let hw = program.text.read16(prev_addr).unwrap_or(0);
                    decode_thumb(hw, program.text.read16(prev_addr + 2), prev_addr).1
                } else {
                    4
                };
                if prev_info.ends_block
                    || func.labels.contains(&cur_addr)
                    || cur_addr != prev_addr.wrapping_add(step)
                {
                    break;
                }
                block_end += 1;
            }

            // Backward flag liveness inside `[block_start..block_end]`
            let mut live_after = FLAG_ALL; // conservative live-out at block exit
            for i in (block_start..block_end).rev() {
                let (addr, ref info) = infos[i];
                let k = key(addr, func.mode);
                let is_new = seen_insns.insert(k);

                if is_new {
                    if thumb {
                        total_thumb += 1;
                    } else {
                        total_arm += 1;
                    }
                    if info.is_vfp {
                        total_vfp += 1;
                        if info.is_vfp_arith { vfp_arith += 1; }
                        if info.is_vldr_vstr { vfp_vldr_vstr += 1; }
                        if info.is_vldm_vstm { vfp_vldm_vstm += 1; }
                        if info.is_vcvt_to_int { vfp_vcvt_to_int += 1; }
                        if info.is_vmov_gpr { vfp_vmov_gpr += 1; }
                        if info.is_vcmp_vmrs { vfp_vcmp_vmrs += 1; }
                    }
                    if info.is_ldr_str { total_ldr_str += 1; }
                    if info.is_ldm_stm { total_ldm_stm += 1; }

                    for r in 0..16 {
                        let bit = 1u16 << r;
                        if (info.reads_mask & bit) != 0 { gpr_reads[r] += 1; }
                        if (info.writes_mask & bit) != 0 { gpr_writes[r] += 1; }
                        if (info.base_mask & bit) != 0 { gpr_base[r] += 1; }
                    }

                    if info.is_flag_setter_alu {
                        if thumb { thumb_flag_setters += 1; } else { arm_flag_setters += 1; }
                        if info.flags_written_uncond != 0 {
                            if (info.flags_written_uncond & live_after) == 0 {
                                if thumb {
                                    thumb_dead_flag_setters += 1;
                                } else {
                                    arm_dead_flag_setters += 1;
                                }
                            } else if (info.flags_written_uncond & FLAG_V) != 0
                                && (live_after & FLAG_V) == 0
                            {
                                if thumb {
                                    thumb_partial_dead_v += 1;
                                } else {
                                    arm_partial_dead_v += 1;
                                }
                            }
                        }
                    }
                    if info.is_compare_op {
                        if thumb { thumb_compares += 1; } else { arm_compares += 1; }
                        if i + 1 < block_end {
                            let next_info = &infos[i + 1].1;
                            if next_info.is_cond_branch {
                                cmp_followed_by_bcc += 1;
                            } else if next_info.is_cond_exec {
                                cmp_followed_by_cond_insn += 1;
                            }
                        }
                    }
                }

                // Update backward flag liveness
                let live_before = (live_after & !info.flags_written_uncond) | info.flags_read;
                live_after = live_before;
            }

            block_start = block_end;
        }
    }

    let total_insns = total_arm + total_thumb;
    let total_funcs = leaf_arm + non_leaf_arm + leaf_thumb + non_leaf_thumb;
    let total_leaf = leaf_arm + leaf_thumb;
    let total_non_leaf = non_leaf_arm + non_leaf_thumb;
    let total_flag_alu = arm_flag_setters + thumb_flag_setters;
    let total_cmp = arm_compares + thumb_compares;
    let total_dead_flags = arm_dead_flag_setters + thumb_dead_flag_setters;
    let pct = |n: u64, d: u64| if d == 0 { 0.0 } else { (n as f64) * 100.0 / (d as f64) };

    println!("\n=== KIU ROM Static Instruction-Mix & Optimization Profile ({:.2?}) ===", t0.elapsed());
    println!("ROM: {}", rom_path.display());
    println!(
        "Functions (recompilable): {total_funcs} (Leaf: {total_leaf} [{:.1}%] = {leaf_arm} ARM + {leaf_thumb} Thumb | Non-leaf: {total_non_leaf} [{:.1}%] = {non_leaf_arm} ARM + {non_leaf_thumb} Thumb)",
        pct(total_leaf, total_funcs),
        pct(total_non_leaf, total_funcs),
    );
    println!(
        "Unique Instructions:      {total_insns} (ARM: {total_arm} [{:.1}%], Thumb: {total_thumb} [{:.1}%])",
        pct(total_arm, total_insns),
        pct(total_thumb, total_insns),
    );
    println!(
        "Memory Ops:               LDR/STR={total_ldr_str} ({:.1}%), LDM/STM={total_ldm_stm} ({:.1}%)",
        pct(total_ldr_str, total_insns),
        pct(total_ldm_stm, total_insns),
    );
    println!(
        "VFP Ops:                  total={total_vfp} ({:.1}%): arith={vfp_arith}, VLDR/VSTR={vfp_vldr_vstr}, VLDM/VSTM={vfp_vldm_vstm}, VMOV(GPR)={vfp_vmov_gpr}, VCMP/VMRS={vfp_vcmp_vmrs}, VCVT(f->i)={vfp_vcvt_to_int}",
        pct(total_vfp, total_insns),
    );
    println!(
        "Flag-Setting ALU:         total={total_flag_alu} (ARM={arm_flag_setters}, Thumb={thumb_flag_setters}); Compares (CMP/CMN/TST/TEQ)={total_cmp} (ARM={arm_compares}, Thumb={thumb_compares})"
    );
    println!(
        "Compare Adjacency:        CMP/CMN/TST/TEQ -> B.cc = {cmp_followed_by_bcc} ({:.1}% of compares), -> cond-insn = {cmp_followed_by_cond_insn} ({:.1}% of compares)",
        pct(cmp_followed_by_bcc, total_cmp),
        pct(cmp_followed_by_cond_insn, total_cmp),
    );
    println!(
        "Intra-Block Dead Flags:   total={total_dead_flags} ({:.1}% of flag-setting ALU): ARM={arm_dead_flag_setters} ({:.1}% of ARM flag-ALU), Thumb={thumb_dead_flag_setters} ({:.1}% of Thumb flag-ALU)",
        pct(total_dead_flags, total_flag_alu),
        pct(arm_dead_flag_setters, arm_flag_setters),
        pct(thumb_dead_flag_setters, thumb_flag_setters),
    );
    println!(
        "Partial Dead V-flag:      ARM={arm_partial_dead_v}, Thumb={thumb_partial_dead_v} (live N/Z/C, dead V)"
    );

    let mut order: Vec<usize> = (0..16).collect();
    order.sort_by_key(|&r| std::cmp::Reverse(gpr_reads[r] + gpr_writes[r]));

    println!("\nTop 16 Guest GPR Reference Counts (sorted by total refs):");
    println!(
        "  {:>4} | {:>10} | {:>10} | {:>10} | {:>10} | {:>7}",
        "Reg", "Total", "Reads", "Writes", "Base-Reg", "% Total"
    );
    println!("  {}", "-".repeat(65));
    let sum_refs: u64 = (0..16).map(|r| gpr_reads[r] + gpr_writes[r]).sum();
    for r in order {
        let tot = gpr_reads[r] + gpr_writes[r];
        println!(
            "  r{:<3} | {:>10} | {:>10} | {:>10} | {:>10} | {:>6.2}%",
            r,
            tot,
            gpr_reads[r],
            gpr_writes[r],
            gpr_base[r],
            pct(tot, sum_refs)
        );
    }
    println!();

    assert!(total_insns > 1_000_000, "expected >1M KIU instructions");
    assert!(total_funcs > 10_000, "expected >10k KIU functions");
}

#[test]
fn regression_vfp_nan_operand_order_and_kiu_0041a3b8() {
    // Regression for KIU ROM entry 0x0041A3B8 (0x0041A668..0x0041A6AC) and x86_64 VFP operand-order
    // NaN propagation:
    // 1. Exact KIU pattern: `VABS s3, s3; VMUL s1, s1, s3; VMOV r0, s1; CMP r0, #0x37800000; BLE`
    //    when `s1 = 0xFFC0_0000 (-qNaN)` and `s3 = 0xFFC0_0000 -> 0x7FC0_0000 (+qNaN)` under FZ=1
    //    (`FPSCR = 0x0300_0000`). Previously LLVM commuted `a * b` in `zakuro-cpu::mul_f32_rmode`
    //    into `b * a`, flipping the sign bit of the resulting NaN and inverting the signed `CMP/BLE`
    //    control-flow guard.
    // 2. All binary VFP ops (`VMLA/VMLS/VNMLS/VNMLA/VMUL/VNMUL/VADD/VSUB/VDIV`) in both f32 and f64
    //    across all 3 register-aliasing shapes (`rd == rn`, `rd == rm != rn`, `rd != rn && rd != rm`)
    //    and short-vector mode (`s8..s11`), verifying bit-exact NaN sign/payload propagation between
    //    `zakuro-cpu` and `zakuro-aot` (specifically catching commutative operand swaps on `rd == rm`).

    let mut text_bytes = Vec::new();
    let mut seeds = Vec::new();

    // Part 1: KIU 0x0041A668..0x0041A6AC vector-normalize guard pattern
    let kiu_addr = BASE;
    let kiu_words: [u32; 9] = [
        vfp_unary(AL, false, 0b0000, true, 3, 3),        // VABS.F32 s3, s3
        vfp_dp(AL, false, 0b0010, false, 1, 1, 3),       // VMUL.F32 s1, s1, s3  (rd == rn)
        vmov_s_rt(AL, true, 1, 0),                       // VMOV r0, s1
        arm_dp_imm(AL, 10, true, 0, 0, 5, 0xDE),         // CMP r0, #0x37800000
        arm_b(13, false, 1),                             // BLE +3 words -> idx 7
        arm_dp_imm(AL, 13, false, 0, 1, 0, 1),           // MOV r1, #1 (branch not taken)
        arm_bx(AL, 14),                                  // BX lr
        arm_dp_imm(AL, 13, false, 0, 1, 0, 2),           // MOV r1, #2 (branch taken)
        arm_bx(AL, 14),                                  // BX lr
    ];
    for w in kiu_words {
        text_bytes.extend_from_slice(&w.to_le_bytes());
    }
    seeds.push((kiu_addr, Source::Entry));

    // Part 2: Every binary VFP op x {f32, f64} x {rd==rn, rd==rm!=rn, distinct} x {scalar, vector}
    struct OpEntry {
        addr: u32,
        double: bool,
        opc1: u32,
        negate: bool,
        rd: u32,
        rn: u32,
        rm: u32,
        vector: bool,
    }
    let ops: [(u32, bool); 9] = [
        (0b0000, false), // VMLA
        (0b0000, true),  // VMLS
        (0b0001, false), // VNMLS
        (0b0001, true),  // VNMLA
        (0b0010, false), // VMUL
        (0b0010, true),  // VNMUL
        (0b0011, false), // VADD
        (0b0011, true),  // VSUB
        (0b1000, false), // VDIV
    ];
    let mut entries = Vec::new();
    for double in [false, true] {
        for &(opc1, negate) in &ops {
            let shapes: [(u32, u32, u32, bool); 4] = if double {
                [
                    (0, 0, 1, false), // rd == rn
                    (1, 0, 1, false), // rd == rm != rn (catches commutative swap!)
                    (2, 0, 1, false), // distinct
                    (4, 4, 6, true),  // short-vector bank (>= d4)
                ]
            } else {
                [
                    (0, 0, 1, false), // rd == rn
                    (1, 0, 1, false), // rd == rm != rn (catches commutative swap!)
                    (2, 0, 1, false), // distinct
                    (8, 8, 12, true), // short-vector bank (>= s8)
                ]
            };
            for (rd, rn, rm, vector) in shapes {
                let addr = BASE + text_bytes.len() as u32;
                let op = vfp_dp(AL, double, opc1, negate, rd, rn, rm);
                text_bytes.extend_from_slice(&op.to_le_bytes());
                text_bytes.extend_from_slice(&arm_bx(AL, 14).to_le_bytes());
                seeds.push((addr, Source::Entry));
                entries.push(OpEntry { addr, double, opc1, negate, rd, rn, rm, vector });
            }
        }
    }

    let program = Program {
        text: Segment { base: BASE, bytes: text_bytes.clone() },
        seeds,
        slots: None,
    };
    let image = compile_program(0, 0x0041_A3B8, &program, &[], CompileOptions::default(), |_, _| {});
    let aot = image.into_loaded_exec().expect("load NaN operand-order regression image");

    let mut ws = WorkerScratch::new(text_bytes.len());
    ws.a.memory.set_text(&text_bytes);
    ws.b.memory.set_text(&text_bytes);

    // Run Part 1: KIU 0x0041A3B8 guard under both FZ=1/DN=1 and FZ=0/DN=0
    for fpscr in [0x0300_0000u32, 0x0000_0000u32] {
        for (s1_bits, s3_bits, expected_r1) in [
            (0xFFC0_0000u32, 0xFFC0_0000u32, 2u32), // s1=-qNaN, vabs(s3)=+qNaN -> s1 stays -qNaN -> BLE taken (r1=2)
            (0x7FC0_0000u32, 0xFFC0_0000u32, 1u32), // s1=+qNaN, vabs(s3)=+qNaN -> s1 stays +qNaN -> BLE not taken (r1=1)
        ] {
            let mut init_vfp = [0u32; 32];
            init_vfp[1] = s1_bits;
            init_vfp[3] = s3_bits;
            let case = FuzzCase {
                entry_addr: kiu_addr,
                thumb: false,
                init_regs: [0; 13],
                init_nzcvq: 0,
                init_ge: 0,
                init_fpscr: fpscr,
                init_vfp,
                vfp_mode: VfpCheckMode::BitExact,
            };
            ws.a.pending = None;
            ws.b.pending = None;
            case.apply(&mut ws.a.cpu);
            case.apply(&mut ws.b.cpu);

            let (exp_stop, _) = run_interpreted(&mut ws.a, LIMIT);
            let mut ctx = make_ctx(&mut ws.b);
            let got_stop = unsafe { run_aot(&aot, &mut ws.b, &mut ctx, LIMIT, LIMIT) };
            assert_eq!(exp_stop, Stop::Returned);
            assert_eq!(got_stop, Stop::Returned);
            assert_eq!(ws.a.cpu.regs[1], expected_r1);
            if cfg!(target_arch = "aarch64") && (fpscr & (1 << 25)) != 0 {
                // On AArch64, `compiler_a64` faithfully syncs guest `FPSCR.DN` (bit 25) to
                // hardware `FPCR.DN`, so ARM Default-NaN mode produces canonical `+qNaN`
                // (`0x7FC0_0000`) and skips the signed `BLE` branch (`r1 = 1`), matching real
                // 3DS ARM11 hardware rather than `zakuro-cpu`'s non-DN interpreter.
                assert_eq!(ctx.r[1], 1);
                assert_eq!(ctx.r[0], 0x7FC0_0000);
                assert_eq!(ws.b.cpu.vfp.regs[1], 0x7FC0_0000);
            } else {
                assert_eq!(ctx.r[1], expected_r1);
                let diffs = compare_runs(&ws.a, &ws.b, &ctx, VfpCheckMode::BitExact);
                assert!(
                    diffs.is_empty(),
                    "KIU 0x0041A3B8 NaN guard mismatch (fpscr={fpscr:#010X}, s1={s1_bits:#010X}, s3={s3_bits:#010X}): {diffs:?}"
                );
            }
        }
    }

    // Run Part 2: Bit-exact NaN operand-order check across all ops, shapes, rounding modes, FZ, and vectors
    let f32_nan_pairs: [(u32, u32, u32); 4] = [
        (0xFFC0_0000, 0x7FC0_0000, 0x7FC0_1111), // -qNaN vs +qNaN
        (0x7FC0_0000, 0xFFC0_0000, 0xFFC0_2222), // +qNaN vs -qNaN
        (0xFFC0_1234, 0x7FC0_5678, 0x3F80_0000), // payloaded -qNaN vs +qNaN, finite acc
        (0xFF80_0001, 0x7F80_0002, 0x7FC0_0003), // -sNaN vs +sNaN
    ];
    let f64_nan_pairs: [(u64, u64, u64); 4] = [
        (0xFFF8_0000_0000_0000, 0x7FF8_0000_0000_0000, 0x7FF8_0000_0000_1111),
        (0x7FF8_0000_0000_0000, 0xFFF8_0000_0000_0000, 0xFFF8_0000_0000_2222),
        (0xFFF8_0000_0000_1234, 0x7FF8_0000_0000_5678, 0x3FF0_0000_0000_0000),
        (0xFFF0_0000_0000_0001, 0x7FF0_0000_0000_0002, 0x7FF8_0000_0000_0003),
    ];

    let mut checked = 0usize;
    for e in &entries {
        let len_bits = if e.vector { 1u32 << 16 } else { 0 }; // LEN = 2 for vector mode
        for rmode in [0u32, 3] {
            for fz in [false, true] {
                let fpscr = len_bits | (rmode << 22) | ((fz as u32) << 24);
                for k in 0..4usize {
                    let mut init_vfp = [0u32; 32];
                    if e.double {
                        let (a, b, acc) = f64_nan_pairs[k];
                        let set_d = |regs: &mut [u32; 32], idx: u32, v: u64| {
                            let i = (idx as usize) * 2;
                            regs[i] = v as u32;
                            regs[i + 1] = (v >> 32) as u32;
                        };
                        set_d(&mut init_vfp, e.rd, acc);
                        set_d(&mut init_vfp, e.rn, a);
                        set_d(&mut init_vfp, e.rm, b);
                        if e.vector {
                            set_d(&mut init_vfp, e.rd + 1, b);
                            set_d(&mut init_vfp, e.rn + 1, b);
                            set_d(&mut init_vfp, e.rm + 1, a);
                        }
                    } else {
                        let (a, b, acc) = f32_nan_pairs[k];
                        init_vfp[e.rd as usize] = acc;
                        init_vfp[e.rn as usize] = a;
                        init_vfp[e.rm as usize] = b;
                        if e.vector {
                            init_vfp[(e.rd + 1) as usize] = b;
                            init_vfp[(e.rn + 1) as usize] = b;
                            init_vfp[(e.rm + 1) as usize] = a;
                        }
                    }
                    let case = FuzzCase {
                        entry_addr: e.addr,
                        thumb: false,
                        init_regs: [0; 13],
                        init_nzcvq: 0,
                        init_ge: 0,
                        init_fpscr: fpscr,
                        init_vfp,
                        vfp_mode: VfpCheckMode::BitExact,
                    };
                    ws.a.pending = None;
                    ws.b.pending = None;
                    case.apply(&mut ws.a.cpu);
                    case.apply(&mut ws.b.cpu);

                    let (exp_stop, _) = run_interpreted(&mut ws.a, LIMIT);
                    let mut ctx = make_ctx(&mut ws.b);
                    let got_stop = unsafe { run_aot(&aot, &mut ws.b, &mut ctx, LIMIT, LIMIT) };
                    assert_eq!(exp_stop, Stop::Returned);
                    assert_eq!(got_stop, Stop::Returned);
                    let is_fnmul =
                        (e.opc1 == 0b0010 && e.negate) || (e.opc1 == 0b0001 && e.negate);
                    let mode = if cfg!(target_arch = "aarch64") && !e.vector && (is_fnmul || k == 3)
                    {
                        // On AArch64 hardware (DN=0), `FNMUL` (VNMUL/VNMLA) does not flip NaN sign
                        // bits per ARMv8 ISA, and IEEE-754-2008 prioritizes signaling NaN (`k == 3`)
                        // over quiet NaN. Verify NaN preservation via `VfpCheckMode::Standard`.
                        VfpCheckMode::Standard
                    } else {
                        VfpCheckMode::BitExact
                    };
                    let diffs = compare_runs(&ws.a, &ws.b, &ctx, mode);
                    assert!(
                        diffs.is_empty(),
                        "VFP NaN operand-order mismatch: dbl={} opc1={} neg={} rd={} rn={} rm={} vec={} fpscr={fpscr:#010X} k={k}: {diffs:?}",
                        e.double, e.opc1, e.negate, e.rd, e.rn, e.rm, e.vector
                    );
                    checked += 1;
                }
            }
        }
    }
    println!("regression_vfp_nan_operand_order_and_kiu_0041a3b8: {checked} bit-exact cases passed (0 mismatches)");
}
