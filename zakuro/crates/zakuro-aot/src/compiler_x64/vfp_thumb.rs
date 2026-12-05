//! x86_64 AOT lowering for VFPv2 floating-point and Thumb-1 instructions.

#![allow(dead_code)]

use crate::discover::Mode;
use crate::runtime::offsets;
use crate::x64::{
    AluOp, ShiftOp, cc, RAX, RBX, RCX, RDX, R10, R11, R15, XMM0, XMM1, XMM2,
};

use super::{pinned_gpr, ColdTail, FnEmitter, SpanWord, StubId, VfpReg, FLAG_C};

#[inline(always)]
fn vfp_reg(double: bool, idx: u8) -> VfpReg {
    if double { VfpReg::D(idx) } else { VfpReg::S(idx) }
}

#[inline(always)]
fn emit_vfp_mov(em: &mut FnEmitter<'_>, double: bool, dst: u8, src: u8) {
    if dst == src {
        return;
    }
    if double {
        em.buf.movsd_xmm_xmm(dst, src);
    } else {
        em.buf.movss_xmm_xmm(dst, src);
    }
}

impl FnEmitter<'_> {
    pub(crate) fn vfp_data_processing(&mut self, a: u32, op: u32) -> bool {
        let coproc = (op >> 8) & 0xF;
        if coproc != 10 && coproc != 11 {
            return self.emit_interpret(a, op);
        }
        let double = coproc == 11;
        let (vd, vn, vm) = ((op >> 12) & 0xF, (op >> 16) & 0xF, op & 0xF);
        let (d_bit, n_bit, m_bit) = (
            (op & (1 << 22)) != 0,
            (op & (1 << 7)) != 0,
            (op & (1 << 5)) != 0,
        );
        let (rd, rn, rm) = if double {
            (dreg(vd, d_bit), dreg(vn, n_bit), dreg(vm, m_bit))
        } else {
            (sreg(vd, d_bit), sreg(vn, n_bit), sreg(vm, m_bit))
        };
        let negate = (op & (1 << 6)) != 0;
        let vop = match ((op >> 20) & 0b1011, negate) {
            (0b0000, false) => 0, // VMLA:  acc + a*b
            (0b0000, true) => 1,  // VMLS:  acc - a*b
            (0b0001, false) => 2, // VNMLS: -acc + a*b = (a*b) - acc
            (0b0001, true) => 3,  // VNMLA: -acc - a*b = -(a*b) - acc
            (0b0010, false) => 4, // VMUL:  a * b
            (0b0010, true) => 5,  // VNMUL: -(a * b)
            (0b0011, false) => 6, // VADD:  a + b
            (0b0011, true) => 7,  // VSUB:  a - b
            (0b1000, false) => 8, // VDIV:  a / b
            (0b1011, true) => return vfp_extension(self, a, op, double, rd, rm),
            _ => return self.emit_interpret(a, op),
        };

        vfp_maybe_vector(self, double, vop, rd, rn, rm, |em| {
            let reg_d = vfp_reg(double, rd);
            let reg_n = vfp_reg(double, rn);
            let reg_m = vfp_reg(double, rm);
            let x_n = em.vfp_read(reg_n, 0);
            let x_m = em.vfp_read(reg_m, 1u16 << x_n);

            if vop <= 3 {
                // Non-FMA chained VFPv2 multiply-accumulate: round product first, then add/sub.
                emit_vfp_mov(em, double, XMM0, x_n);
                emit_vfp_mul(em, double, XMM0, x_m);
                if vop == 3 {
                    emit_vfp_negate(em, double, XMM0);
                }
                let x_d = em.vfp_read_write(reg_d, 0);
                match vop {
                    0 => emit_vfp_add(em, double, x_d, XMM0),
                    1 => emit_vfp_sub(em, double, x_d, XMM0),
                    _ => {
                        emit_vfp_sub(em, double, XMM0, x_d);
                        emit_vfp_mov(em, double, x_d, XMM0);
                    }
                }
                return;
            }

            if rd == rn {
                let x_d = em.vfp_write(reg_d, 1u16 << x_m);
                match vop {
                    4 => emit_vfp_mul(em, double, x_d, x_m),
                    5 => {
                        emit_vfp_mul(em, double, x_d, x_m);
                        emit_vfp_negate(em, double, x_d);
                    }
                    6 => emit_vfp_add(em, double, x_d, x_m),
                    7 => emit_vfp_sub(em, double, x_d, x_m),
                    _ => emit_vfp_div(em, double, x_d, x_m),
                }
            } else if rd == rm {
                // Always preserve exact ARM operand order `(Vn, Vm)` even for `VADD`/`VMUL`/`VNMUL`:
                // x86 SSE2 returns the first operand (`dst`) when both operands are NaN, so swapping
                // `Vn` and `Vm` would invert NaN sign/payload propagation.
                emit_vfp_mov(em, double, XMM0, x_n);
                match vop {
                    4 => emit_vfp_mul(em, double, XMM0, x_m),
                    5 => {
                        emit_vfp_mul(em, double, XMM0, x_m);
                        emit_vfp_negate(em, double, XMM0);
                    }
                    6 => emit_vfp_add(em, double, XMM0, x_m),
                    7 => emit_vfp_sub(em, double, XMM0, x_m),
                    _ => emit_vfp_div(em, double, XMM0, x_m),
                }
                let x_d = em.vfp_write(reg_d, 0);
                emit_vfp_mov(em, double, x_d, XMM0);
            } else {
                let x_d = em.vfp_write(reg_d, (1u16 << x_n) | (1u16 << x_m));
                emit_vfp_mov(em, double, x_d, x_n);
                match vop {
                    4 => emit_vfp_mul(em, double, x_d, x_m),
                    5 => {
                        emit_vfp_mul(em, double, x_d, x_m);
                        emit_vfp_negate(em, double, x_d);
                    }
                    6 => emit_vfp_add(em, double, x_d, x_m),
                    7 => emit_vfp_sub(em, double, x_d, x_m),
                    _ => emit_vfp_div(em, double, x_d, x_m),
                }
            }
        })
    }

    pub(crate) fn vfp_register_transfer(&mut self, a: u32, op: u32) -> bool {
        let coproc = (op >> 8) & 0xF;
        let load = (op & (1 << 20)) != 0;
        let rt = (op >> 12) & 0xF;
        match (coproc, (op >> 21) & 7) {
            (10 | 11, 7) if ((op >> 16) & 0xF) == 1 => {
                if !load {
                    // VMSR FPSCR, Rt — update *ctx.fpscr and sync MXCSR FTZ/DAZ/RC!
                    self.load_gpr(RAX, rt, a + 8);
                    self.buf.ldr_r64_mem(RCX, RBX, offsets::CTX_FPSCR as i32);
                    self.buf.str_r32_mem(RAX, RCX, 0);
                    super::emit_sync_mxcsr_from_eax(&mut self.buf);
                } else if rt == 15 {
                    // VMRS APSR_nzcv, FPSCR (`FMSTAT`)
                    self.buf.ldr_r64_mem(RCX, RBX, offsets::CTX_FPSCR as i32);
                    self.buf.ldr_r32_mem(RAX, RCX, 0);
                    self.buf.alu_r32_imm32(AluOp::And, RAX, 0xF000_0000u32 as i32);
                    self.buf.mov_r32_r32(R15, RAX);
                } else {
                    self.buf.ldr_r64_mem(RCX, RBX, offsets::CTX_FPSCR as i32);
                    self.buf.ldr_r32_mem(RAX, RCX, 0);
                    self.store_gpr(rt, RAX);
                }
                true
            }
            (10 | 11, 0) | (11, 1) if rt != 15 => {
                let sn = sreg(
                    (op >> 16) & 0xF,
                    (coproc == 11 && ((op >> 21) & 7) == 1) || (op & (1 << 7)) != 0,
                );
                if load {
                    let x_n = self.vfp_read(VfpReg::S(sn), 0);
                    if let Some(p) = pinned_gpr(rt) {
                        self.buf.movd_r32_xmm(p, x_n);
                    } else {
                        self.buf.movd_r32_xmm(RAX, x_n);
                        self.store_gpr(rt, RAX);
                    }
                } else {
                    let x_n = self.vfp_write(VfpReg::S(sn), 0);
                    let r_src = self.read_gpr(rt, a + 8, RAX);
                    self.buf.movd_xmm_r32(x_n, r_src);
                }
                true
            }
            _ => self.emit_interpret(a, op),
        }
    }

    pub(crate) fn vfp_load_store(&mut self, a: u32, op: u32) -> bool {
        let coproc = (op >> 8) & 0xF;
        if coproc != 10 && coproc != 11 {
            return self.emit_interpret(a, op);
        }
        let double = coproc == 11;
        if ((op >> 21) & 0x7F) == 0b110_0010 {
            return vfp_move_pair(self, a, op, double);
        }
        let load = (op & (1 << 20)) != 0;
        let pre = (op & (1 << 24)) != 0;
        let up = (op & (1 << 23)) != 0;
        let writeback = (op & (1 << 21)) != 0;
        let rn = (op >> 16) & 0xF;
        if writeback && rn == 15 {
            return self.emit_interpret(a, op);
        }
        let offset = (op & 0xFF) * 4;
        let (vd, d_bit) = ((op >> 12) & 0xF, (op & (1 << 22)) != 0);
        let first = if double {
            dreg(vd, d_bit) as u32
        } else {
            sreg(vd, d_bit) as u32
        };
        let is_scalar = pre && !writeback;
        let count = if is_scalar {
            1
        } else if double {
            (op & 0xFF) / 2
        } else {
            op & 0xFF
        };

        // PC-relative `.text` float/double literal pool folding (`VLDR Sd/Dd, [PC, ±#imm]`):
        if self.options.fold_text_literals && load && rn == 15 && is_scalar {
            let lit = if up {
                (a + 8).wrapping_add(offset)
            } else {
                (a + 8).wrapping_sub(offset)
            };
            let bytes = if double { 8u32 } else { 4u32 };
            if lit >= self.text.base && lit.saturating_add(bytes) <= self.text.end() {
                if !double {
                    if let Some(bits) = self.text.read32(lit) {
                        self.folded_spans.push((lit, lit + 4));
                        let sd = first as u8;
                        let x_d = self.vfp_write(VfpReg::S(sd), 0);
                        self.buf.mov_r32_imm32(RAX, bits);
                        self.buf.movd_xmm_r32(x_d, RAX);
                        return true;
                    }
                } else if let (Some(lo), Some(hi)) =
                    (self.text.read32(lit), self.text.read32(lit + 4))
                {
                    self.folded_spans.push((lit, lit + 8));
                    let dd = (first & 15) as u8;
                    let x_d = self.vfp_write(VfpReg::D(dd), 0);
                    let bits64 = (lo as u64) | ((hi as u64) << 32);
                    self.buf.mov_r64_imm64(RAX, bits64);
                    self.buf.movq_xmm_r64(x_d, RAX);
                    return true;
                }
            }
        }

        // Scalar single-precision `VLDR Sd` / `VSTR Sd`: transfer directly through `VfpCache`!
        // (`slow_read32` / `slow_write32` preserve `XMM8..XMM15`.)
        if is_scalar && !double {
            let p_delta = if up { offset } else { offset.wrapping_neg() };
            let addr_reg = if p_delta == 0 {
                self.read_gpr(rn, a + 8, R10)
            } else if let Some(rn_p) = pinned_gpr(rn) {
                self.buf.lea_r32_mem(R10, rn_p, p_delta as i32);
                R10
            } else {
                self.load_gpr(R10, rn, a + 8);
                self.buf.alu_r32_imm32(AluOp::Add, R10, p_delta as i32);
                R10
            };
            let sd = (first & 31) as u8;
            if load {
                let x_d = self.vfp_write(VfpReg::S(sd), 0);
                self.emit_read32(addr_reg, RAX);
                self.buf.movd_xmm_r32(x_d, RAX);
            } else {
                let x_s = self.vfp_read(VfpReg::S(sd), 0);
                self.buf.movd_r32_xmm(R11, x_s);
                self.emit_write32(addr_reg, R11);
            }
            return true;
        }

        // Scalar double `VLDR Dd`/`VSTR Dd` only evicts `Dd`; multi-word `VLDM`/`VSTM` flushes cache.
        if is_scalar {
            self.vfp_flush_and_evict(VfpReg::D((first & 15) as u8), RAX);
        } else {
            self.flush_vfp_cache();
        }

        let p_delta = match (up, is_scalar) {
            (true, true) => offset,
            (true, false) => 0,
            (false, _) => offset.wrapping_neg(),
        };
        if let Some(rn_p) = pinned_gpr(rn) {
            if p_delta != 0 {
                self.buf.lea_r32_mem(R10, rn_p, p_delta as i32);
            } else {
                self.buf.mov_r32_r32(R10, rn_p);
            }
        } else {
            self.load_gpr(R10, rn, a + 8);
            if p_delta != 0 {
                self.buf.alu_r32_imm32(AluOp::Add, R10, p_delta as i32);
            }
        }

        let words: Vec<SpanWord> = (0..count.max(1))
            .flat_map(|i| {
                if double {
                    vec![(first + i) * 2, (first + i) * 2 + 1]
                } else {
                    vec![first + i]
                }
            })
            .map(|w| SpanWord::Vfp((w & 31) as u8))
            .collect();
        emit_span(self, load, &words);

        if writeback {
            let fin_delta = if up { offset } else { offset.wrapping_neg() };
            let wb_delta = fin_delta.wrapping_sub(p_delta);
            if wb_delta != 0 {
                self.buf.alu_r32_imm32(AluOp::Add, R10, wb_delta as i32);
            }
            self.store_gpr(rn, R10);
        }
        true
    }

    pub(crate) fn lower_thumb(&mut self, a: u32, op: u32, second: u32) -> bool {
        match op >> 13 {
            0b000 if ((op >> 11) & 3) == 0b11 => {
                // ADD / SUB 3-reg or 3-bit imm
                let field = (op >> 6) & 7;
                let rn = (op >> 3) & 7;
                let rd = op & 7;
                let sub = (op & (1 << 9)) != 0;
                let op_kind = if sub { AluOp::Sub } else { AluOp::Add };
                if (op & (1 << 10)) != 0 {
                    let dst = pinned_gpr(rd).unwrap_or(RAX);
                    if self.current_live_flags == 0 && rd != rn {
                        if let Some(rn_p) = pinned_gpr(rn) {
                            let disp = if sub { (field as i32).wrapping_neg() } else { field as i32 };
                            self.buf.lea_r32_mem(dst, rn_p, disp);
                            self.store_gpr(rd, dst);
                            return true;
                        }
                    }
                    self.load_gpr(dst, rn, a + 4);
                    self.buf.alu_r32_imm32(op_kind, dst, field as i32);
                    self.store_gpr(rd, dst);
                } else {
                    let rm_reg = self.read_gpr(field, a + 4, RCX);
                    let dst = match pinned_gpr(rd) {
                        Some(p) if p != rm_reg || rd == rn => p,
                        _ => RAX,
                    };
                    self.load_gpr(dst, rn, a + 4);
                    self.buf.alu_r32_r32(op_kind, dst, rm_reg);
                    self.store_gpr(rd, dst);
                }
                if sub {
                    self.set_nzcv_sub();
                } else {
                    self.set_nzcv_add();
                }
                true
            }
            0b000 => {
                // LSL / LSR / ASR imm5
                let amount = ((op >> 6) & 0x1F) as u8;
                let rm = (op >> 3) & 7;
                let rd = op & 7;
                let need_carry = (self.current_live_flags & FLAG_C) != 0;
                let dst = pinned_gpr(rd).unwrap_or(R10);
                self.load_gpr(dst, rm, a + 4);
                let carry = match ((op >> 11) & 3, amount) {
                    (0, 0) => None,
                    (0, n) => {
                        if need_carry {
                            self.buf.mov_r32_r32(RDX, dst);
                            self.buf.shift_r32_imm(ShiftOp::Shr, RDX, 32 - n);
                            self.buf.alu_r32_imm32(AluOp::And, RDX, 1);
                        }
                        self.buf.shift_r32_imm(ShiftOp::Shl, dst, n);
                        need_carry.then_some(RDX)
                    }
                    (1, 0) => {
                        if need_carry {
                            self.buf.mov_r32_r32(RDX, dst);
                            self.buf.shift_r32_imm(ShiftOp::Shr, RDX, 31);
                        }
                        self.buf.mov_r32_imm32(dst, 0);
                        need_carry.then_some(RDX)
                    }
                    (1, n) => {
                        if need_carry {
                            self.buf.mov_r32_r32(RDX, dst);
                            if n > 1 {
                                self.buf.shift_r32_imm(ShiftOp::Shr, RDX, n - 1);
                            }
                            self.buf.alu_r32_imm32(AluOp::And, RDX, 1);
                        }
                        self.buf.shift_r32_imm(ShiftOp::Shr, dst, n);
                        need_carry.then_some(RDX)
                    }
                    (_, 0) => {
                        if need_carry {
                            self.buf.mov_r32_r32(RDX, dst);
                            self.buf.shift_r32_imm(ShiftOp::Shr, RDX, 31);
                        }
                        self.buf.shift_r32_imm(ShiftOp::Sar, dst, 31);
                        need_carry.then_some(RDX)
                    }
                    (_, n) => {
                        if need_carry {
                            self.buf.mov_r32_r32(RDX, dst);
                            if n > 1 {
                                self.buf.shift_r32_imm(ShiftOp::Shr, RDX, n - 1);
                            }
                            self.buf.alu_r32_imm32(AluOp::And, RDX, 1);
                        }
                        self.buf.shift_r32_imm(ShiftOp::Sar, dst, n);
                        need_carry.then_some(RDX)
                    }
                };
                self.store_gpr(rd, dst);
                if self.need_logical_flags(carry.is_some()) {
                    self.buf.test_r32_r32(dst, dst);
                    self.update_logical_flags(carry);
                }
                true
            }
            0b001 => {
                // MOV / CMP / ADD / SUB imm8
                let rd = (op >> 8) & 7;
                let imm = op & 0xFF;
                match (op >> 11) & 3 {
                    0 => {
                        let want_flags = self.need_logical_flags(false);
                        if let Some(p) = pinned_gpr(rd) {
                            self.buf.mov_r32_imm32(p, imm);
                            if want_flags {
                                self.buf.test_r32_r32(p, p);
                                self.update_logical_flags(None);
                            }
                        } else if !want_flags {
                            self.buf.str_imm32_mem(RBX, (offsets::CTX_R0 as i32) + (rd as i32) * 4, imm);
                        } else {
                            self.buf.mov_r32_imm32(RAX, imm);
                            self.store_gpr(rd, RAX);
                            self.buf.test_r32_r32(RAX, RAX);
                            self.update_logical_flags(None);
                        }
                    }
                    1 => {
                        let r = self.read_gpr(rd, a + 4, RAX);
                        self.buf.alu_r32_imm32(AluOp::Cmp, r, imm as i32);
                        self.set_nzcv_sub();
                    }
                    2 => {
                        let dst = pinned_gpr(rd).unwrap_or(RAX);
                        self.load_gpr(dst, rd, a + 4);
                        self.buf.alu_r32_imm32(AluOp::Add, dst, imm as i32);
                        self.store_gpr(rd, dst);
                        self.set_nzcv_add();
                    }
                    _ => {
                        let dst = pinned_gpr(rd).unwrap_or(RAX);
                        self.load_gpr(dst, rd, a + 4);
                        self.buf.alu_r32_imm32(AluOp::Sub, dst, imm as i32);
                        self.store_gpr(rd, dst);
                        self.set_nzcv_sub();
                    }
                }
                true
            }
            0b010 if (op & (1 << 12)) != 0 => {
                // Reg-offset load/store
                let rd = op & 7;
                let rb = (op >> 3) & 7;
                let ro = (op >> 6) & 7;
                let ro_reg = self.read_gpr(ro, a + 4, RAX);
                self.load_gpr(R10, rb, a + 4);
                self.buf.alu_r32_r32(AluOp::Add, R10, ro_reg);
                let signed = (op & (1 << 9)) != 0;
                let dst = pinned_gpr(rd).unwrap_or(RAX);
                match ((op >> 10) & 3, signed) {
                    (0, true) => {
                        let v = self.read_gpr(rd, a + 4, R11);
                        self.emit_write16(R10, v);
                    }
                    (1, true) => {
                        self.emit_read8(R10, dst, true);
                        self.store_gpr(rd, dst);
                    }
                    (2, true) => {
                        self.emit_read16(R10, dst, false);
                        self.store_gpr(rd, dst);
                    }
                    (_, true) => {
                        self.emit_read16(R10, dst, true);
                        self.store_gpr(rd, dst);
                    }
                    (0, false) => {
                        let v = self.read_gpr(rd, a + 4, R11);
                        self.emit_write32(R10, v);
                    }
                    (1, false) => {
                        let v = self.read_gpr(rd, a + 4, R11);
                        self.emit_write8(R10, v);
                    }
                    (2, false) => {
                        self.emit_read32(R10, dst);
                        self.store_gpr(rd, dst);
                    }
                    (_, false) => {
                        self.emit_read8(R10, dst, false);
                        self.store_gpr(rd, dst);
                    }
                }
                true
            }
            0b010 if (op & (1 << 11)) != 0 => {
                // LDR Rd, [PC, #imm]
                let rd = (op >> 8) & 7;
                let lit = ((a + 4) & !3).wrapping_add((op & 0xFF) * 4);
                if self.options.fold_text_literals
                    && lit >= self.text.base
                    && lit.saturating_add(4) <= self.text.end()
                {
                    if let Some(val) = self.text.read32(lit) {
                        self.folded_spans.push((lit, lit + 4));
                        if let Some(p) = pinned_gpr(rd) {
                            self.buf.mov_r32_imm32(p, val);
                        } else {
                            self.buf.str_imm32_mem(RBX, (offsets::CTX_R0 as i32) + (rd as i32) * 4, val);
                        }
                        return true;
                    }
                }
                self.buf.mov_r32_imm32(R10, lit);
                let dst = pinned_gpr(rd).unwrap_or(RAX);
                self.emit_read32(R10, dst);
                self.store_gpr(rd, dst);
                true
            }
            0b010 if (op & (1 << 10)) != 0 => thumb_high_register(self, a, op),
            0b010 => thumb_alu(self, a, op),
            0b011 => {
                let rd = op & 7;
                let rb = (op >> 3) & 7;
                let byte = (op & (1 << 12)) != 0;
                let off = ((op >> 6) & 0x1F) * if byte { 1 } else { 4 };
                let addr_reg = if off == 0 {
                    self.read_gpr(rb, a + 4, R10)
                } else if let Some(rb_p) = pinned_gpr(rb) {
                    self.buf.lea_r32_mem(R10, rb_p, off as i32);
                    R10
                } else {
                    self.load_gpr(R10, rb, a + 4);
                    self.buf.alu_r32_imm32(AluOp::Add, R10, off as i32);
                    R10
                };
                match ((op & (1 << 11)) != 0, byte) {
                    (true, false) => {
                        let dst = pinned_gpr(rd).unwrap_or(RAX);
                        self.emit_read32(addr_reg, dst);
                        self.store_gpr(rd, dst);
                    }
                    (true, true) => {
                        let dst = pinned_gpr(rd).unwrap_or(RAX);
                        self.emit_read8(addr_reg, dst, false);
                        self.store_gpr(rd, dst);
                    }
                    (false, false) => {
                        let v = self.read_gpr(rd, a + 4, R11);
                        self.emit_write32(addr_reg, v);
                    }
                    (false, true) => {
                        let v = self.read_gpr(rd, a + 4, R11);
                        self.emit_write8(addr_reg, v);
                    }
                }
                true
            }
            0b100 if (op & (1 << 12)) != 0 => {
                let rd = (op >> 8) & 7;
                let off = (op & 0xFF) * 4;
                let sp_reg = pinned_gpr(13).unwrap();
                let addr_reg = if off == 0 {
                    sp_reg
                } else {
                    self.buf.lea_r32_mem(R10, sp_reg, off as i32);
                    R10
                };
                if (op & (1 << 11)) != 0 {
                    let dst = pinned_gpr(rd).unwrap_or(RAX);
                    self.emit_read32(addr_reg, dst);
                    self.store_gpr(rd, dst);
                } else {
                    let v = self.read_gpr(rd, a + 4, R11);
                    self.emit_write32(addr_reg, v);
                }
                true
            }
            0b100 => {
                let rd = op & 7;
                let rb = (op >> 3) & 7;
                let off = ((op >> 6) & 0x1F) * 2;
                let addr_reg = if off == 0 {
                    self.read_gpr(rb, a + 4, R10)
                } else if let Some(rb_p) = pinned_gpr(rb) {
                    self.buf.lea_r32_mem(R10, rb_p, off as i32);
                    R10
                } else {
                    self.load_gpr(R10, rb, a + 4);
                    self.buf.alu_r32_imm32(AluOp::Add, R10, off as i32);
                    R10
                };
                if (op & (1 << 11)) != 0 {
                    let dst = pinned_gpr(rd).unwrap_or(RAX);
                    self.emit_read16(addr_reg, dst, false);
                    self.store_gpr(rd, dst);
                } else {
                    let v = self.read_gpr(rd, a + 4, R11);
                    self.emit_write16(addr_reg, v);
                }
                true
            }
            0b101 if (op & (1 << 12)) != 0 => thumb_misc(self, a, op),
            0b101 => {
                let rd = (op >> 8) & 7;
                let off = (op & 0xFF) * 4;
                let dst = pinned_gpr(rd).unwrap_or(RAX);
                if (op & (1 << 11)) != 0 {
                    let sp_reg = pinned_gpr(13).unwrap();
                    if off != 0 {
                        self.buf.lea_r32_mem(dst, sp_reg, off as i32);
                    } else {
                        self.buf.mov_r32_r32(dst, sp_reg);
                    }
                } else {
                    self.buf.mov_r32_imm32(dst, ((a + 4) & !3).wrapping_add(off));
                }
                self.store_gpr(rd, dst);
                true
            }
            0b110 if (op & (1 << 12)) != 0 => match (op >> 8) & 0xF {
                0xF => self.emit_svc(a + 2, op & 0xFF),
                0xE => self.emit_interpret(a, op),
                c => {
                    let s8 = (((op & 0xFF) << 24) as i32 >> 24) as u32;
                    let target = (a + 4).wrapping_add(s8 << 1);
                    if self.mode == Mode::Thumb && self.labels.contains(&target) {
                        self.emit_cond_local_branch(c, target);
                    } else {
                        let skip = self.emit_cond_skip(c);
                        let _ = self.emit_jump(target, true);
                        self.patch_cond_skip(skip);
                    }
                    true
                }
            },
            0b110 => {
                // LDMIA / STMIA
                let rb = (op >> 8) & 7;
                let list = op & 0xFF;
                if list == 0 {
                    let dst = pinned_gpr(rb).unwrap_or(RAX);
                    self.load_gpr(dst, rb, a + 4);
                    self.buf.alu_r32_imm32(AluOp::Add, dst, 0x40);
                    self.store_gpr(rb, dst);
                    return true;
                }
                let load = (op & (1 << 11)) != 0;
                let span = list.count_ones() * 4;
                self.load_gpr(R10, rb, a + 4);
                let words: Vec<SpanWord> = (0..8)
                    .filter(|i| (list & (1 << i)) != 0)
                    .map(|r| SpanWord::Gpr(r as u8))
                    .collect();
                emit_span(self, load, &words);
                if !(load && (list & (1 << rb)) != 0) {
                    self.buf.alu_r32_imm32(AluOp::Add, R10, span as i32);
                    self.store_gpr(rb, R10);
                }
                true
            }
            _ => match op >> 11 {
                0b11100 => {
                    let s11 = (((op & 0x7FF) << 21) as i32 >> 21) as u32;
                    self.emit_jump((a + 4).wrapping_add(s11 << 1), true)
                }
                0b11110 if matches!(second >> 11, 0b11111 | 0b11101) => {
                    let high = ((((op & 0x7FF) << 21) as i32 >> 21) << 12) as u32;
                    let target = (a + 4).wrapping_add(high).wrapping_add((second & 0x7FF) << 1);
                    if (second >> 11) == 0b11111 {
                        self.emit_call((a + 4) | 1, target, true)
                    } else {
                        self.emit_call((a + 4) | 1, target & !3, false)
                    }
                }
                _ => self.emit_interpret(a, op),
            },
        }
    }
}

#[inline(always)]
fn sreg(vd: u32, extra: bool) -> u8 {
    (((vd << 1) | (extra as u32)) & 31) as u8
}

#[inline(always)]
fn dreg(vd: u32, extra: bool) -> u8 {
    ((((extra as u32) << 4) | vd) & 15) as u8
}

#[inline(always)]
fn emit_vfp_load(em: &mut FnEmitter<'_>, double: bool, xmm: u8, base: u8, disp: i32) {
    if double {
        em.buf.movsd_load(xmm, base, disp);
    } else {
        em.buf.movss_load(xmm, base, disp);
    }
}

#[inline(always)]
fn emit_vfp_store(em: &mut FnEmitter<'_>, double: bool, base: u8, disp: i32, xmm: u8) {
    if double {
        em.buf.movsd_store(base, disp, xmm);
    } else {
        em.buf.movss_store(base, disp, xmm);
    }
}

#[inline(always)]
fn emit_vfp_add(em: &mut FnEmitter<'_>, double: bool, dst: u8, src: u8) {
    if double {
        em.buf.addsd(dst, src);
    } else {
        em.buf.addss(dst, src);
    }
}

#[inline(always)]
fn emit_vfp_sub(em: &mut FnEmitter<'_>, double: bool, dst: u8, src: u8) {
    if double {
        em.buf.subsd(dst, src);
    } else {
        em.buf.subss(dst, src);
    }
}

#[inline(always)]
fn emit_vfp_mul(em: &mut FnEmitter<'_>, double: bool, dst: u8, src: u8) {
    if double {
        em.buf.mulsd(dst, src);
    } else {
        em.buf.mulss(dst, src);
    }
}

#[inline(always)]
fn emit_vfp_div(em: &mut FnEmitter<'_>, double: bool, dst: u8, src: u8) {
    if double {
        em.buf.divsd(dst, src);
    } else {
        em.buf.divss(dst, src);
    }
}

#[inline(always)]
fn emit_vfp_negate(em: &mut FnEmitter<'_>, double: bool, xmm: u8) {
    if double {
        em.buf.mov_r64_imm64(RCX, 0x8000_0000_0000_0000);
        em.buf.movq_xmm_r64(XMM2, RCX);
        em.buf.xorpd(xmm, XMM2);
    } else {
        em.buf.mov_r32_imm32(RCX, 0x8000_0000);
        em.buf.movd_xmm_r32(XMM2, RCX);
        em.buf.xorps(xmm, XMM2);
    }
}

fn vfp_maybe_vector<F>(
    em: &mut FnEmitter<'_>,
    double: bool,
    op_code: u32,
    rd: u8,
    rn: u8,
    rm: u8,
    scalar_body: F,
) -> bool
where
    F: FnOnce(&mut FnEmitter<'_>),
{
    let bank = if double { 4 } else { 8 };
    if !em.options.emit_vfp_vectors || rd < bank {
        scalar_body(em);
        return true;
    }
    // Check `(*ctx.fpscr & 0x0007_0000) != 0` (`FPSCR.LEN` bits [18:16]):
    em.flush_vfp_cache();
    em.buf.ldr_r64_mem(RAX, RBX, offsets::CTX_FPSCR as i32);
    em.buf.ldr_r32_mem(RAX, RAX, 0);
    em.buf.test_r32_imm32(RAX, 0x0007_0000);
    let j_vec = em.buf.jcc_rel32(cc::NZ);

    scalar_body(em);
    em.flush_vfp_cache();
    let resume_pos = em.buf.pos();
    let packed = ((double as u32) << 20)
        | ((op_code & 0xF) << 16)
        | (((rd as u32) & 31) << 10)
        | (((rn as u32) & 31) << 5)
        | ((rm as u32) & 31);
    em.cold_tails.push(ColdTail::VfpVector { j_vec, resume_pos, packed });
    true
}

fn vfp_extension(em: &mut FnEmitter<'_>, a: u32, op: u32, double: bool, rd: u8, rm: u8) -> bool {
    let top = (op & (1 << 7)) != 0;
    match ((op >> 16) & 0xF, top) {
        (0b0000 | 0b0001, _) => {
            let second = ((op >> 16) & 1) != 0;
            let vop = 9 + (((second as u32) << 1) | (top as u32));
            vfp_maybe_vector(em, double, vop, rd, rd, rm, |em| {
                let reg_d = vfp_reg(double, rd);
                let reg_m = vfp_reg(double, rm);
                match (second, top) {
                    (false, false) => {
                        // VMOV (raw bit copy without flushing subnormals)
                        if rd != rm {
                            let x_m = em.vfp_read(reg_m, 0);
                            let x_d = em.vfp_write(reg_d, 1u16 << x_m);
                            emit_vfp_mov(em, double, x_d, x_m);
                        }
                    }
                    (false, true) => {
                        // VABS (clear sign bit via andps/andpd)
                        let x_m = em.vfp_read(reg_m, 0);
                        let x_d = em.vfp_write(reg_d, 1u16 << x_m);
                        emit_vfp_mov(em, double, x_d, x_m);
                        if double {
                            em.buf.mov_r64_imm64(RCX, 0x7FFF_FFFF_FFFF_FFFF);
                            em.buf.movq_xmm_r64(XMM2, RCX);
                            em.buf.andpd(x_d, XMM2);
                        } else {
                            em.buf.mov_r32_imm32(RCX, 0x7FFF_FFFF);
                            em.buf.movd_xmm_r32(XMM2, RCX);
                            em.buf.andps(x_d, XMM2);
                        }
                    }
                    (true, false) => {
                        // VNEG (flip sign bit via xorps/xorpd)
                        let x_m = em.vfp_read(reg_m, 0);
                        let x_d = em.vfp_write(reg_d, 1u16 << x_m);
                        emit_vfp_mov(em, double, x_d, x_m);
                        emit_vfp_negate(em, double, x_d);
                    }
                    (true, true) => {
                        // VSQRT
                        let x_m = em.vfp_read(reg_m, 0);
                        let x_d = em.vfp_write(reg_d, 1u16 << x_m);
                        if double {
                            em.buf.sqrtsd(x_d, x_m);
                        } else {
                            em.buf.sqrtss(x_d, x_m);
                        }
                    }
                }
            })
        }
        (0b0100 | 0b0101, _) => {
            // VCMP / VCMPE (against register or 0.0)
            let cmp_zero = ((op >> 16) & 0xF) == 0b0101;
            let x_d = em.vfp_read(vfp_reg(double, rd), 0);
            let x_m = if cmp_zero {
                em.buf.xorps(XMM1, XMM1);
                XMM1
            } else {
                em.vfp_read(vfp_reg(double, rm), 1u16 << x_d)
            };
            if double {
                em.buf.ucomisd(x_d, x_m);
            } else {
                em.buf.ucomiss(x_d, x_m);
            }
            // Capture x86 EFLAGS into FPSCR[31:28] BEFORE any flag-clobbering op!
            // GT: 0b0010 (0x2), LT (CF=1): 0b1000 (0x8), EQ (ZF=1): 0b0110 (0x6), Unordered (PF=1): 0b0011 (0x3)
            em.buf.mov_r32_imm32(RAX, 0x2000_0000);
            em.buf.mov_r32_imm32(RCX, 0x8000_0000);
            em.buf.cmovcc_r32_r32(cc::B, RAX, RCX);
            em.buf.mov_r32_imm32(RCX, 0x6000_0000);
            em.buf.cmovcc_r32_r32(cc::E, RAX, RCX);
            em.buf.mov_r32_imm32(RCX, 0x3000_0000);
            em.buf.cmovcc_r32_r32(cc::P, RAX, RCX);

            em.buf.ldr_r64_mem(RCX, RBX, offsets::CTX_FPSCR as i32);
            em.buf.ldr_r32_mem(RDX, RCX, 0);
            em.buf.alu_r32_imm32(AluOp::And, RDX, 0x0FFF_FFFF);
            em.buf.alu_r32_r32(AluOp::Or, RDX, RAX);
            em.buf.str_r32_mem(RDX, RCX, 0);
            true
        }
        (0b0111, true) => {
            // VCVT.F32.F64 / VCVT.F64.F32
            let (vd, vm) = ((op >> 12) & 0xF, op & 0xF);
            let (d_bit, m_bit) = ((op & (1 << 22)) != 0, (op & (1 << 5)) != 0);
            if double {
                let sd = sreg(vd, d_bit);
                let x_m = em.vfp_read(VfpReg::D(rm), 0);
                let x_d = em.vfp_write(VfpReg::S(sd), 1u16 << x_m);
                em.buf.cvtsd2ss(x_d, x_m);
            } else {
                let sm = sreg(vm, m_bit);
                let dd = dreg(vd, d_bit);
                let x_m = em.vfp_read(VfpReg::S(sm), 0);
                let x_d = em.vfp_write(VfpReg::D(dd), 1u16 << x_m);
                em.buf.cvtss2sd(x_d, x_m);
            }
            true
        }
        (0b1000, _) => {
            // VCVT from integer (`top` == signed)
            let src = sreg(op & 0xF, (op & (1 << 5)) != 0);
            let x_src = em.vfp_read(VfpReg::S(src), 0);
            // `movd_r32_xmm` zero-extends into 64-bit `RCX` (safe for unsigned `cvtsi2*_r64`).
            em.buf.movd_r32_xmm(RCX, x_src);
            let x_d = em.vfp_write(vfp_reg(double, rd), 0);
            if !double {
                if top {
                    em.buf.cvtsi2ss_r32(x_d, RCX);
                } else {
                    em.buf.cvtsi2ss_r64(x_d, RCX);
                }
            } else if top {
                em.buf.cvtsi2sd_r32(x_d, RCX);
            } else {
                em.buf.cvtsi2sd_r64(x_d, RCX);
            }
            true
        }
        (0b1100 | 0b1101, _) => {
            // VCVT / VCVTR float -> integer fast path (with exact cold fallback for NaN/Inf/overflow/MIN)
            let signed = ((op >> 16) & 1) != 0;
            let round_zero = top;
            let sd = sreg((op >> 12) & 0xF, (op & (1 << 22)) != 0);
            let packed = ((double as u32) << 12)
                | ((signed as u32) << 11)
                | ((round_zero as u32) << 10)
                | (((sd as u32) & 31) << 5)
                | ((rm as u32) & 31);
            let x_src = em.vfp_read(vfp_reg(double, rm), 0);
            let x_dst = em.vfp_write(VfpReg::S(sd), 1u16 << x_src);
            let j_slow = if signed {
                match (double, round_zero) {
                    (false, true) => em.buf.cvttss2si_r32(RCX, x_src),
                    (false, false) => em.buf.cvtss2si_r32(RCX, x_src),
                    (true, true) => em.buf.cvttsd2si_r32(RCX, x_src),
                    (true, false) => em.buf.cvtsd2si_r32(RCX, x_src),
                }
                em.buf.alu_r32_imm32(AluOp::Cmp, RCX, i32::MIN);
                em.buf.jcc_rel32(cc::E)
            } else {
                match (double, round_zero) {
                    (false, true) => em.buf.cvttss2si_r64(RCX, x_src),
                    (false, false) => em.buf.cvtss2si_r64(RCX, x_src),
                    (true, true) => em.buf.cvttsd2si_r64(RCX, x_src),
                    (true, false) => em.buf.cvtsd2si_r64(RCX, x_src),
                }
                em.buf.mov_r64_r64(RDX, RCX);
                em.buf.shift_r64_imm(ShiftOp::Shr, RDX, 32);
                em.buf.test_r32_r32(RDX, RDX);
                em.buf.jcc_rel32(cc::NZ)
            };
            em.buf.movd_xmm_r32(x_dst, RCX);
            let resume_pos = em.buf.pos();
            em.cold_tails.push(ColdTail::VfpToInt {
                j_slow,
                resume_pos,
                packed,
                src_xmm: x_src,
                src_double: double,
                src_idx: rm,
                dst_xmm: x_dst,
                dst_sd: sd,
            });
            true
        }
        _ => em.emit_interpret(a, op),
    }
}

fn vfp_move_pair(em: &mut FnEmitter<'_>, a: u32, op: u32, double: bool) -> bool {
    let load = (op & (1 << 20)) != 0;
    let rt = (op >> 12) & 0xF;
    let rt2 = (op >> 16) & 0xF;
    if rt == 15 || rt2 == 15 {
        return em.emit_interpret(a, op);
    }
    let (vm, m_bit) = (op & 0xF, (op & (1 << 5)) != 0);
    let (low, high) = if double {
        let dm = dreg(vm, m_bit);
        ((dm * 2) & 31, (dm * 2 + 1) & 31)
    } else {
        let sm = sreg(vm, m_bit);
        (sm, (sm + 1) & 31)
    };
    if load {
        let x_lo = em.vfp_read(VfpReg::S(low), 0);
        if let Some(p) = pinned_gpr(rt) {
            em.buf.movd_r32_xmm(p, x_lo);
        } else {
            em.buf.movd_r32_xmm(RCX, x_lo);
            em.store_gpr(rt, RCX);
        }
        let x_hi = em.vfp_read(VfpReg::S(high), 0);
        if let Some(p) = pinned_gpr(rt2) {
            em.buf.movd_r32_xmm(p, x_hi);
        } else {
            em.buf.movd_r32_xmm(RCX, x_hi);
            em.store_gpr(rt2, RCX);
        }
    } else {
        let r1 = em.read_gpr(rt, a + 8, RCX);
        let x_lo = em.vfp_write_with(VfpReg::S(low), 0, RAX);
        em.buf.movd_xmm_r32(x_lo, r1);
        let r2 = em.read_gpr(rt2, a + 8, RCX);
        let x_hi = em.vfp_write_with(VfpReg::S(high), 0, RAX);
        em.buf.movd_xmm_r32(x_hi, r2);
    }
    true
}

/// Emits a fast single-page span transfer with out-of-line per-word fallback and 64-bit coalescing.
/// `R10d` must hold starting guest address `p`. `R10` is preserved across both fast and slow paths!
fn emit_span(em: &mut FnEmitter<'_>, load: bool, regs: &[SpanWord]) {
    em.emit_words_span(load, regs);
}

fn thumb_alu(em: &mut FnEmitter<'_>, a: u32, op: u32) -> bool {
    let rd = op & 7;
    let rs = (op >> 3) & 7;
    match (op >> 6) & 0xF {
        0x0 => {
            let dst = pinned_gpr(rd).unwrap_or(RAX);
            let src = em.read_gpr(rs, a + 4, RCX);
            em.load_gpr(dst, rd, a + 4);
            em.buf.alu_r32_r32(AluOp::And, dst, src);
            em.store_gpr(rd, dst);
            em.update_logical_flags(None);
        }
        0x1 => {
            let dst = pinned_gpr(rd).unwrap_or(RAX);
            let src = em.read_gpr(rs, a + 4, RCX);
            em.load_gpr(dst, rd, a + 4);
            em.buf.alu_r32_r32(AluOp::Xor, dst, src);
            em.store_gpr(rd, dst);
            em.update_logical_flags(None);
        }
        kind @ (0x2 | 0x3 | 0x4 | 0x7) => {
            em.load_gpr(RAX, rd, a + 4);
            em.load_gpr(RCX, rs, a + 4);
            let stub = match kind {
                0x2 => StubId::ShiftLslC,
                0x3 => StubId::ShiftLsrC,
                0x4 => StubId::ShiftAsrC,
                _ => StubId::ShiftRorC,
            };
            em.stub_call(stub);
            em.store_gpr(rd, RAX);
            if em.need_logical_flags(true) {
                em.buf.test_r32_r32(RAX, RAX);
                em.update_logical_flags(Some(RDX));
            }
        }
        0x5 => {
            let dst = pinned_gpr(rd).unwrap_or(RAX);
            let src = em.read_gpr(rs, a + 4, RCX);
            em.load_gpr(dst, rd, a + 4);
            em.buf.bt_r32_imm8(R15, 29);
            em.buf.alu_r32_r32(AluOp::Adc, dst, src);
            em.store_gpr(rd, dst);
            em.set_nzcv_add();
        }
        0x6 => {
            let dst = pinned_gpr(rd).unwrap_or(RAX);
            let src = em.read_gpr(rs, a + 4, RCX);
            em.load_gpr(dst, rd, a + 4);
            em.buf.bt_r32_imm8(R15, 29);
            em.buf.cmc();
            em.buf.alu_r32_r32(AluOp::Sbb, dst, src);
            em.store_gpr(rd, dst);
            em.set_nzcv_sub();
        }
        0x8 => {
            let r_d = em.read_gpr(rd, a + 4, RAX);
            let r_s = em.read_gpr(rs, a + 4, RCX);
            em.buf.test_r32_r32(r_d, r_s);
            em.update_logical_flags(None);
        }
        0x9 => {
            let dst = pinned_gpr(rd).unwrap_or(RAX);
            em.load_gpr(dst, rs, a + 4);
            em.buf.neg_r32(dst);
            em.store_gpr(rd, dst);
            em.set_nzcv_sub();
        }
        0xA => {
            let r_d = em.read_gpr(rd, a + 4, RAX);
            let r_s = em.read_gpr(rs, a + 4, RCX);
            em.buf.alu_r32_r32(AluOp::Cmp, r_d, r_s);
            em.set_nzcv_sub();
        }
        0xB => {
            em.load_gpr(RAX, rd, a + 4);
            let r_s = em.read_gpr(rs, a + 4, RCX);
            em.buf.alu_r32_r32(AluOp::Add, RAX, r_s);
            em.set_nzcv_add();
        }
        0xC => {
            let dst = pinned_gpr(rd).unwrap_or(RAX);
            let src = em.read_gpr(rs, a + 4, RCX);
            em.load_gpr(dst, rd, a + 4);
            em.buf.alu_r32_r32(AluOp::Or, dst, src);
            em.store_gpr(rd, dst);
            em.update_logical_flags(None);
        }
        0xD => {
            let dst = pinned_gpr(rd).unwrap_or(RAX);
            let src = em.read_gpr(rs, a + 4, RCX);
            em.load_gpr(dst, rd, a + 4);
            em.buf.imul_r32_r32(dst, src);
            em.store_gpr(rd, dst);
            if em.need_logical_flags(false) {
                em.buf.test_r32_r32(dst, dst);
                em.update_logical_flags(None);
            }
        }
        0xE => {
            let dst = pinned_gpr(rd).unwrap_or(RAX);
            em.load_gpr(dst, rd, a + 4);
            em.load_gpr(RCX, rs, a + 4);
            em.buf.not_r32(RCX);
            em.buf.alu_r32_r32(AluOp::And, dst, RCX);
            em.store_gpr(rd, dst);
            em.update_logical_flags(None);
        }
        _ => {
            let dst = pinned_gpr(rd).unwrap_or(RAX);
            em.load_gpr(dst, rs, a + 4);
            em.buf.not_r32(dst);
            em.store_gpr(rd, dst);
            if em.need_logical_flags(false) {
                em.buf.test_r32_r32(dst, dst);
                em.update_logical_flags(None);
            }
        }
    }
    true
}

fn thumb_high_register(em: &mut FnEmitter<'_>, a: u32, op: u32) -> bool {
    let rd = (op & 7) | ((op >> 4) & 8);
    let rs = (op >> 3) & 0xF;
    match (op >> 8) & 3 {
        0 if rd == 15 => {
            em.load_gpr(RAX, rs, a + 4);
            em.buf.alu_r32_imm32(AluOp::Add, RAX, (a + 4) as i32);
            // Non-interworking Thumb PC write keeps `ctx.thumb = 1` and aligns `(val | 1) & !1 == val & !1`.
            em.buf.alu_r32_imm32(AluOp::Or, RAX, 1);
            em.emit_jump_to_reg(RAX)
        }
        0 => {
            let src = em.read_gpr(rs, a + 4, RAX);
            let dst = pinned_gpr(rd).unwrap_or(RCX);
            em.load_gpr(dst, rd, a + 4);
            em.buf.alu_r32_r32(AluOp::Add, dst, src);
            em.store_gpr(rd, dst);
            true
        }
        1 => {
            let r_s = em.read_gpr(rs, a + 4, RAX);
            let r_d = em.read_gpr(rd, a + 4, RCX);
            em.buf.alu_r32_r32(AluOp::Cmp, r_d, r_s);
            em.set_nzcv_sub();
            true
        }
        2 if rd == 15 && rs == 14 => {
            em.load_gpr(RAX, rs, a + 4);
            em.buf.alu_r32_imm32(AluOp::Or, RAX, 1);
            em.emit_return_to_reg(RAX)
        }
        2 if rd == 15 => {
            em.load_gpr(RAX, rs, a + 4);
            em.buf.alu_r32_imm32(AluOp::Or, RAX, 1);
            em.emit_jump_to_reg(RAX)
        }
        2 => {
            if let Some(p) = pinned_gpr(rd) {
                em.load_gpr(p, rs, a + 4);
            } else {
                let src = em.read_gpr(rs, a + 4, RAX);
                em.store_gpr(rd, src);
            }
            true
        }
        _ if (op & (1 << 7)) != 0 => {
            // Thumb BLX Rm (`RAX` holds target `Rm`)
            em.flush_vfp_cache();
            em.load_gpr(RAX, rs, a + 4);
            let next = a + 2;
            em.buf.str_imm32_mem(RBX, (offsets::CTX_R0 as i32) + 14 * 4, next | 1);

            em.buf.mov_r32_r32(RCX, RAX);
            em.buf.alu_r32_imm32(AluOp::And, RCX, 1);
            em.buf.str_r8_mem(RCX, RBX, offsets::CTX_THUMB as i32);
            em.buf.mov_r32_r32(RDX, RAX);
            em.buf.alu_r32_imm32(AluOp::And, RAX, !3u32 as i32);
            em.buf.alu_r32_imm32(AluOp::And, RDX, !1u32 as i32);
            em.buf.test_r32_r32(RCX, RCX);
            em.buf.cmovcc_r32_r32(cc::NZ, RAX, RDX);
            em.buf.str_r32_mem(RAX, RBX, (offsets::CTX_R0 as i32) + 15 * 4);

            em.emit_depth_check(None);
            em.stub_call(StubId::IndirectCall);
            em.emit_post_call_guard(next, true, true);
            true
        }
        _ if rs == 14 => {
            em.load_gpr(RAX, rs, a + 4);
            em.emit_return_to_reg(RAX)
        }
        _ => {
            em.load_gpr(RAX, rs, a + 4);
            em.emit_jump_to_reg(RAX)
        }
    }
}

fn thumb_misc(em: &mut FnEmitter<'_>, a: u32, op: u32) -> bool {
    let rd = op & 7;
    let rm = (op >> 3) & 7;
    match (op >> 8) & 0xF {
        0b0000 => {
            let off = ((op & 0x7F) * 4) as i32;
            let sp_reg = pinned_gpr(13).unwrap();
            if (op & (1 << 7)) != 0 {
                em.buf.alu_r32_imm32(AluOp::Sub, sp_reg, off);
            } else {
                em.buf.alu_r32_imm32(AluOp::Add, sp_reg, off);
            }
            true
        }
        0b0010 => {
            let src = em.read_gpr(rm, a + 4, RAX);
            let dst = pinned_gpr(rd).unwrap_or(RAX);
            match (op >> 6) & 3 {
                0 => em.buf.movsx_r32_r16(dst, src),
                1 => em.buf.movsx_r32_r8(dst, src),
                2 => em.buf.movzx_r32_r16(dst, src),
                _ => em.buf.movzx_r32_r8(dst, src),
            }
            em.store_gpr(rd, dst);
            true
        }
        0b1010 => {
            em.load_gpr(RAX, rm, a + 4);
            match (op >> 6) & 3 {
                0 => em.buf.bswap_r32(RAX),
                1 => {
                    em.buf.mov_r32_r32(RCX, RAX);
                    em.buf.alu_r32_imm32(AluOp::And, RAX, 0x00FF_00FF);
                    em.buf.shift_r32_imm(ShiftOp::Shl, RAX, 8);
                    em.buf.alu_r32_imm32(AluOp::And, RCX, 0xFF00_FF00u32 as i32);
                    em.buf.shift_r32_imm(ShiftOp::Shr, RCX, 8);
                    em.buf.alu_r32_r32(AluOp::Or, RAX, RCX);
                }
                3 => {
                    em.buf.mov_r32_r32(RCX, RAX);
                    em.buf.shift_r32_imm(ShiftOp::Shl, RAX, 8);
                    em.buf.alu_r32_imm32(AluOp::And, RAX, 0xFF00);
                    em.buf.shift_r32_imm(ShiftOp::Shr, RCX, 8);
                    em.buf.alu_r32_imm32(AluOp::And, RCX, 0xFF);
                    em.buf.alu_r32_r32(AluOp::Or, RAX, RCX);
                    em.buf.movsx_r32_r16(RAX, RAX);
                }
                _ => return em.emit_interpret(a, op),
            }
            em.store_gpr(rd, RAX);
            true
        }
        0b0110 | 0b1111 => true,
        0b0100 | 0b0101 | 0b1100 | 0b1101 => {
            let list = op & 0xFF;
            let extra = (op & (1 << 8)) != 0;
            let count = list.count_ones() + (extra as u32);
            if count == 0 {
                return em.emit_interpret(a, op);
            }
            let mut words: Vec<SpanWord> = (0..8)
                .filter(|i| (list & (1 << i)) != 0)
                .map(|r| SpanWord::Gpr(r as u8))
                .collect();
            let sp_reg = pinned_gpr(13).unwrap();
            if (op & (1 << 11)) != 0 {
                // POP
                em.buf.mov_r32_r32(R10, sp_reg);
                if extra {
                    words.push(SpanWord::Gpr(15));
                }
                emit_span(em, true, &words);
                em.buf.lea_r32_mem(sp_reg, R10, (count * 4) as i32);
                if extra {
                    em.buf.ldr_r32_mem(RAX, RBX, (offsets::CTX_R0 as i32) + 15 * 4);
                    return em.emit_return_to_reg(RAX);
                }
            } else {
                // PUSH
                em.buf.lea_r32_mem(R10, sp_reg, ((count * 4) as i32).wrapping_neg());
                if extra {
                    words.push(SpanWord::Gpr(14));
                }
                emit_span(em, false, &words);
                em.buf.mov_r32_r32(sp_reg, R10);
            }
            true
        }
        _ => em.emit_interpret(a, op),
    }
}
