use std::collections::{BTreeMap, BTreeSet};

use iced_x86::{FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register};

use super::locate::{Layout, abi, call_target, decode_arm64, unwrap_arm64_call};
use super::surface_resolver::x64_function;
use crate::utils::arm64::{Addressing, Ins, writes_gpr};
use crate::utils::image::Image;

#[derive(Clone, Copy)]
pub(super) struct ComputedFields {
    pub(super) foreground: Option<usize>,
    pub(super) background: usize,
    pub(super) border_color: usize,
    pub(super) opacity: usize,
    pub(super) font_size: Option<usize>,
    pub(super) font_weight: Option<usize>,
    pub(super) font_family: Option<usize>,
    pub(super) font_style: Option<usize>,
    pub(super) line_height: Option<usize>,
    pub(super) letter_spacing: Option<usize>,
    pub(super) display: Option<usize>,
    pub(super) position: Option<usize>,
    pub(super) sizes: [Option<usize>; 7],
    pub(super) inset: [Option<usize>; 4],
    pub(super) padding: [Option<usize>; 4],
    pub(super) gap: [Option<usize>; 2],
    pub(super) borders: [Option<usize>; 4],
    pub(super) radii: [Option<usize>; 4],
    pub(super) flex_factors: [Option<usize>; 2],
    pub(super) flex_wrap: Option<usize>,
    pub(super) overflow: [Option<usize>; 2],
    pub(super) alignment: [Option<usize>; 2],
    pub(super) box_shadow: Option<Shadows>,
}

#[derive(Clone, Copy)]
pub(super) struct Shadows {
    pub(super) offset: usize,
    pub(super) allocate: usize,
    pub(super) release: usize,
}

const SHADOW_SIZE: u64 = size_of::<super::surface_style::NativeShadow>() as u64;
const SHADOW_ALIGN: u64 = align_of::<super::surface_style::NativeShadow>() as u64;

impl ComputedFields {
    pub(super) fn locate(image: &Image, refine: usize, layout: &Layout) -> Option<Self> {
        if image.arm64 {
            return Self::locate_arm64(image, refine, layout);
        }
        let code = x64_function(image, refine)?;
        // The host copies the CSS value from its refinement into the resolved Style.
        // Identify both base registers from the host ABI, then follow only
        // unchanged scalar/vector loads through a single basic block to their stores.
        let saved = |arg| {
            code.iter()
                .take(14)
                .find(|i| i.mnemonic() == Mnemonic::Mov && i.op0_kind() == OpKind::Register && i.op1_register() == arg)
                .map(|i| i.op0_register())
        };
        let [out_arg, in_arg, ..] = abi(image).0;
        let input = saved(in_arg)?;
        let output = saved(out_arg)?;
        let mut info = InstructionInfoFactory::new();
        let incoming_input = code
            .iter()
            .take_while(|ins| {
                ins.flow_control() == FlowControl::Next
                    && !info.info(ins).used_registers().iter().any(|register| {
                        register.register().full_register() == in_arg
                            && matches!(
                                register.access(),
                                OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite
                            )
                    })
            })
            .count();
        // Optional enum bytes are copied only when they differ from the
        // field's empty tag. Follow the checked byte through that exact store.
        let enum_byte = |field: usize, empty: u8| {
            let mut matches: BTreeSet<_> = code
                .windows(4)
                .enumerate()
                .filter_map(|(index, ops)| {
                    let [load, compare, branch, next] = ops else {
                        return None;
                    };
                    if load.mnemonic() != Mnemonic::Movzx
                        || load.op0_register() != Register::EAX
                        || load.op1_kind() != OpKind::Memory
                        || load.memory_size().size() != 1
                        || (load.memory_base() != input && !(index < incoming_input && load.memory_base() == in_arg))
                        || load.memory_index() != Register::None
                        || load.memory_displacement64() as usize != field
                        || compare.mnemonic() != Mnemonic::Cmp
                        || compare.op0_register() != Register::AL
                        || compare.op1_kind() != OpKind::Immediate8
                        || compare.immediate8() != empty
                    {
                        return None;
                    }
                    let store = match branch.mnemonic() {
                        Mnemonic::Je if branch.near_branch_target() == next.next_ip() => next,
                        Mnemonic::Jne => {
                            let at = code
                                .binary_search_by_key(&branch.near_branch_target(), Instruction::ip)
                                .ok()?;
                            &code[at]
                        }
                        _ => return None,
                    };
                    (store.mnemonic() == Mnemonic::Mov
                        && store.op0_kind() == OpKind::Memory
                        && store.memory_base() == output
                        && store.memory_index() == Register::None
                        && store.op1_register() == Register::AL)
                        .then(|| store.memory_displacement64() as usize)
                })
                .collect();
            let offset = matches.pop_first()?;
            matches.is_empty().then_some(offset)
        };
        let mapped = |field: usize| {
            let mut dest = BTreeSet::new();
            for (idx, ins) in code.iter().enumerate() {
                if !matches!(ins.mnemonic(), Mnemonic::Mov | Mnemonic::Movss | Mnemonic::Movups)
                    || ins.op0_kind() != OpKind::Register
                    || ins.op1_kind() != OpKind::Memory
                    || ins.memory_base() != input
                    || ins.memory_displacement64() as usize != field
                {
                    continue;
                }
                let reg = ins.op0_register();
                for use_ in code.iter().skip(idx + 1).take(10) {
                    if !matches!(use_.mnemonic(), Mnemonic::Mov | Mnemonic::Movss | Mnemonic::Movups) {
                        break;
                    }
                    if use_.op0_kind() == OpKind::Register && use_.op0_register() == reg {
                        break;
                    }
                    if use_.op0_kind() == OpKind::Memory
                        && use_.memory_base() == output
                        && use_.op1_register() == reg
                        && use_.memory_size() == ins.memory_size()
                    {
                        dest.insert(use_.memory_displacement64() as usize);
                        break;
                    }
                }
            }
            (dest.len() == 1).then(|| *dest.first().unwrap())
        };

        let text = text_fields(image, &code, input, output, layout).unwrap_or_default();
        let mut fields = Self::from_copies(layout, mapped, enum_byte, text)?;
        fields.font_family = layout
            .font_family
            .and_then(|field| copied_font_family(image, &code, input, output, field))
            .filter(|&offset| separate_font_slot(offset, fields.background, fields.opacity));
        fields.box_shadow = layout
            .box_shadow
            .and_then(|field| x64_shadows(image, &code, input, output, field));
        Some(fields)
    }

    fn from_copies(
        layout: &Layout,
        mapped: impl Fn(usize) -> Option<usize>,
        enum_byte: impl Fn(usize, u8) -> Option<usize>,
        text: TextComputedFields,
    ) -> Option<Self> {
        let background = mapped(layout.background)?;
        if mapped(layout.background + 16)? != background + 16 {
            return None;
        }
        let length = |field| mapped(field).or_else(|| mapped(field + 4)?.checked_sub(4));
        Some(Self {
            foreground: text.foreground,
            background,
            border_color: mapped(layout.border_color + 4)?.checked_sub(4)?,
            opacity: mapped(layout.opacity + 4)?.checked_sub(4)?,
            font_size: text.font_size,
            font_weight: text.font_weight,
            font_family: None,
            font_style: text.font_style,
            line_height: text.line_height,
            letter_spacing: text.letter_spacing,
            display: enum_byte(layout.display, u8::MAX),
            position: enum_byte(layout.position, 2),
            sizes: [
                layout.size,
                layout.size + 8,
                layout.min_size,
                layout.min_size + 8,
                layout.max_size,
                layout.max_size + 8,
                layout.flex_basis,
            ]
            .map(length),
            inset: std::array::from_fn(|i| length(layout.inset + i * 8)),
            padding: std::array::from_fn(|i| length(layout.padding + i * 8)),
            gap: [layout.gap, layout.gap + 8].map(length),
            borders: std::array::from_fn(|i| mapped(layout.border_widths + i * 8 + 4)?.checked_sub(4)),
            radii: std::array::from_fn(|i| mapped(layout.corner_radii + i * 8 + 4)?.checked_sub(4)),
            flex_factors: [layout.flex_grow, layout.flex_shrink].map(|at| mapped(at + 4)),
            flex_wrap: enum_byte(layout.flex_wrap, u8::MAX),
            overflow: [layout.overflow, layout.overflow + 1].map(|at| enum_byte(at, u8::MAX)),
            alignment: [layout.align_items, layout.justify_content].map(|at| enum_byte(at, u8::MAX)),
            box_shadow: None,
        })
    }

    fn locate_arm64(image: &Image, refine: usize, layout: &Layout) -> Option<Self> {
        let (start, end) = image.function_bounds(refine)?;
        let code = decode_arm64(image, start, end.checked_sub(start)?).ok()?;
        let input = arm64_saved(&code, 1)?;
        let output = arm64_saved(&code, 0)?;
        let incoming = code
            .iter()
            .take_while(|&&(pc, _)| image.try_read_i32(pc).is_some_and(|word| !writes_gpr(word as u32, 1)))
            .count();
        let copies = arm64_copies(image, &code, input, output);
        let mapped = |field| copied_offset(&copies, field);
        let enum_byte = |field, empty: u8| {
            let mut offsets: BTreeSet<_> = code
                .windows(4)
                .enumerate()
                .filter_map(|(index, ops)| {
                    let [
                        (
                            _,
                            Ins::Load {
                                rt,
                                rn,
                                offset,
                                size: 1,
                                mode: Addressing::Offset,
                                simd: false,
                            },
                        ),
                        (
                            _,
                            Ins::Add {
                                rd: 31,
                                rn: compared,
                                imm,
                                flags: true,
                            },
                        ),
                        (_, Ins::BCond { cond, target }),
                        next,
                    ] = *ops
                    else {
                        return None;
                    };
                    let store = match cond {
                        0 if target == next.0 + 4 => next.1,
                        1 => code[code.binary_search_by_key(&target, |&(pc, _)| pc).ok()?].1,
                        _ => return None,
                    };
                    let Ins::Store {
                        rt: value,
                        rn: dest,
                        offset: field_out,
                        size: 1,
                        mode: Addressing::Offset,
                        simd: false,
                    } = store
                    else {
                        return None;
                    };
                    (usize::try_from(offset).ok() == Some(field)
                        && (rn == input || rn == 1 && index < incoming)
                        && rt == compared
                        && compared == value
                        && dest == output
                        && imm == -i64::from(empty))
                    .then(|| usize::try_from(field_out).ok())?
                })
                .collect();
            offsets.pop_first().filter(|_| offsets.is_empty())
        };
        let text = arm64_text_fields(image, &code, input, output, layout).unwrap_or_default();
        let mut fields = Self::from_copies(layout, mapped, enum_byte, text)?;
        fields.box_shadow = layout
            .box_shadow
            .and_then(|field| arm64_shadows(image, &code, input, output, field));
        Some(fields)
    }
}

// Style::refine drops the Style's Vec<BoxShadow> with the element layout and
// clones the refinement's through a helper that allocates after an empty shim.
fn x64_shadows(
    image: &Image,
    code: &[Instruction],
    input: Register,
    output: Register,
    field: usize,
) -> Option<Shadows> {
    let (args, args32) = abi(image);
    if !code.iter().any(|ins| {
        ins.mnemonic() == Mnemonic::Cmp
            && ins.op0_kind() == OpKind::Memory
            && ins.memory_base() == input
            && ins.memory_index() == Register::None
            && ins.memory_displacement64() as usize == field
            && ins.memory_size().size() == 8
    }) {
        return None;
    }
    let immediate = |ins: &Instruction, register| {
        (ins.mnemonic() == Mnemonic::Mov
            && ins.op0_kind() == OpKind::Register
            && ins.op0_register() == register
            && ins.op1_kind() == OpKind::Immediate32)
            .then(|| ins.immediate32())
    };
    let mut found = BTreeSet::new();
    for (index, call) in code.iter().enumerate() {
        let Some(release) = call_target(image, call) else {
            continue;
        };
        let before = &code[index.saturating_sub(6)..index];
        let Some(offset) = before.iter().find_map(|ins| {
            (ins.mnemonic() == Mnemonic::Lea
                && ins.op0_register() == args[0]
                && ins.memory_base() == output
                && ins.memory_index() == Register::None)
                .then(|| ins.memory_displacement64() as usize)
        }) else {
            continue;
        };
        if !before
            .iter()
            .any(|ins| immediate(ins, args32[1]) == Some(SHADOW_ALIGN as u32))
            || !before
                .iter()
                .any(|ins| immediate(ins, args32[2]) == Some(SHADOW_SIZE as u32))
        {
            continue;
        }
        let Some(clone) = code[..index].iter().rev().find_map(|ins| call_target(image, ins)) else {
            continue;
        };
        let Some((start, end)) = image.function_bounds(clone).filter(|&(start, _)| start == clone) else {
            continue;
        };
        let Some(&[shim, allocate, ..]) = super::locate::direct_calls(image, start, end - start, true)
            .ok()
            .as_deref()
        else {
            continue;
        };
        if image.read(shim, 1) == Some(&[0xc3][..]) {
            found.insert((offset, allocate, release));
        }
    }
    let (offset, allocate, release) = found.pop_first().filter(|_| found.is_empty())?;
    Some(Shadows {
        offset,
        allocate,
        release,
    })
}

fn arm64_shadows(image: &Image, code: &[(usize, Ins)], input: u8, output: u8, field: usize) -> Option<Shadows> {
    if !code.iter().any(|&(_, ins)| {
        matches!(ins, Ins::Load { rn, offset, size: 8, mode: Addressing::Offset, simd: false, .. }
            if rn == input && usize::try_from(offset).ok() == Some(field))
    }) {
        return None;
    }
    let mut found = BTreeSet::new();
    for (index, &(pc, ins)) in code.iter().enumerate() {
        let Ins::Bl(target) = ins else { continue };
        let before = &code[index.saturating_sub(6)..index];
        let Some(offset) = before.iter().find_map(|&(_, ins)| match ins {
            Ins::Add {
                rd: 0,
                rn,
                imm,
                flags: false,
            } if rn == output => usize::try_from(imm).ok(),
            _ => None,
        }) else {
            continue;
        };
        let moves = |register, value| {
            before.iter().any(|&(_, ins)| {
                ins == Ins::Mov {
                    rd: register,
                    imm: value,
                }
            })
        };
        if !moves(1, SHADOW_ALIGN) || !moves(2, SHADOW_SIZE) {
            continue;
        }
        let Some(release) = unwrap_arm64_call(image, pc, target) else {
            continue;
        };
        let Some(clone) = code[..index].iter().rev().find_map(|&(pc, ins)| match ins {
            Ins::Bl(target) => unwrap_arm64_call(image, pc, target),
            _ => None,
        }) else {
            continue;
        };
        let Some((start, end)) = image.function_bounds(clone).filter(|&(start, _)| start == clone) else {
            continue;
        };
        let Some(&[shim, allocate, ..]) = super::locate::direct_calls(image, start, end - start, true)
            .ok()
            .as_deref()
        else {
            continue;
        };
        if decode_arm64(image, shim, 4).is_ok_and(|code| matches!(code[..], [(_, Ins::Ret)])) {
            found.insert((offset, allocate, release));
        }
    }
    let (offset, allocate, release) = found.pop_first().filter(|_| found.is_empty())?;
    Some(Shadows {
        offset,
        allocate,
        release,
    })
}

fn arm64_saved(code: &[(usize, Ins)], argument: u8) -> Option<u8> {
    code.iter().take(14).find_map(|&(_, ins)| match ins {
        Ins::MovReg { rd, rm } if rm == argument => Some(rd),
        _ => None,
    })
}

fn copied_offset(copies: &[(usize, usize, usize)], field: usize) -> Option<usize> {
    let mut destinations: BTreeSet<_> = copies
        .iter()
        .filter_map(|&(from, to, size)| {
            let delta = field.checked_sub(from)?;
            (delta < size).then_some(to + delta)
        })
        .collect();
    destinations.pop_first().filter(|_| destinations.is_empty())
}

#[derive(Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TextComputedFields {
    foreground: Option<usize>,
    font_size: Option<usize>,
    font_weight: Option<usize>,
    font_style: Option<usize>,
    line_height: Option<usize>,
    letter_spacing: Option<usize>,
}

fn arm64_text_fields(
    image: &Image,
    code: &[(usize, Ins)],
    input: u8,
    output: u8,
    layout: &Layout,
) -> Option<TextComputedFields> {
    // The text helper takes the same Style and StyleRefinement pointers.
    // Require all three named payload copies in the same helper.
    let mut matches: BTreeSet<_> = code
        .windows(3)
        .filter_map(|ops| {
            let [
                (_, Ins::MovReg { rd: 0, rm: dst }),
                (_, Ins::MovReg { rd: 1, rm: src }),
                (_, Ins::Bl(helper)),
            ] = *ops
            else {
                return None;
            };
            if dst != output || src != input {
                return None;
            }
            let (start, end) = image.function_bounds(helper)?;
            if start != helper {
                return None;
            }
            let body = decode_arm64(image, start, end.checked_sub(start)?).ok()?;
            let copies = arm64_copies(image, &body, arm64_saved(&body, 1)?, arm64_saved(&body, 0)?);
            let payload = |offset| copied_offset(&copies, offset + 4)?.checked_sub(4);
            Some(TextComputedFields {
                foreground: Some(payload(layout.text_color)?),
                font_size: Some(payload(layout.font_size)?),
                font_weight: Some(payload(layout.font_weight)?),
                font_style: layout.font_style.and_then(|offset| copied_offset(&copies, offset)),
                line_height: copied_offset(&copies, layout.line_height).or_else(|| payload(layout.line_height)),
                letter_spacing: layout.letter_spacing.and_then(payload),
            })
        })
        .collect();
    matches.pop_first().filter(|_| matches.is_empty())
}

fn arm64_copies(image: &Image, code: &[(usize, Ins)], input: u8, output: u8) -> Vec<(usize, usize, usize)> {
    // A colour copy can address the payload with ADD before loading it.
    // Accept only a nearby definition in this instruction block.
    let address = |index: usize, register, base, displacement| {
        if register == base {
            return usize::try_from(displacement).ok();
        }
        for &(pc, ins) in code[index.saturating_sub(6)..index].iter().rev() {
            match ins {
                Ins::Add {
                    rd,
                    rn,
                    imm,
                    flags: false,
                } if rd == register && rn == base => {
                    return usize::try_from(imm.checked_add(displacement)?).ok();
                }
                Ins::Bl(_) | Ins::B(_) | Ins::BCond { .. } | Ins::Cbz { .. } | Ins::Tbz { .. } => break,
                _ if writes_gpr(image.try_read_i32(pc)? as u32, register) => break,
                _ => {}
            }
        }
        None
    };
    code.windows(2)
        .enumerate()
        .filter_map(|(index, ops)| match *ops {
            [
                (
                    _,
                    Ins::Load {
                        rt,
                        rn,
                        offset,
                        size,
                        mode: Addressing::Offset,
                        simd,
                    },
                ),
                (
                    _,
                    Ins::Store {
                        rt: value,
                        rn: dest,
                        offset: to,
                        size: written,
                        mode: Addressing::Offset,
                        simd: float,
                    },
                ),
            ] if rt == value && size == written && simd == float => Some((
                address(index, rn, input, offset)?,
                address(index + 1, dest, output, to)?,
                size as usize,
            )),
            [
                (
                    _,
                    Ins::LoadPair {
                        rt,
                        rt2,
                        rn,
                        offset,
                        size,
                        mode: Addressing::Offset,
                        simd,
                    },
                ),
                (
                    _,
                    Ins::StorePair {
                        rt: a,
                        rt2: b,
                        rn: dest,
                        offset: to,
                        size: written,
                        mode: Addressing::Offset,
                        simd: float,
                    },
                ),
            ] if rt == a && rt2 == b && rn == input && dest == output && size == written && simd == float => Some((
                usize::try_from(offset).ok()?,
                usize::try_from(to).ok()?,
                2 * size as usize,
            )),
            [
                (
                    _,
                    Ins::Load {
                        rt,
                        rn,
                        offset,
                        size: 4,
                        mode: Addressing::Offset,
                        simd: true,
                    },
                ),
                (_, next),
            ] if rn == input => {
                let (tag_index, tag_register) = match next {
                    Ins::Mov { rd, imm: 1 } => (index + 2, Some(rd)),
                    Ins::Store { .. } => (index + 1, None),
                    _ => return None,
                };
                let (
                    _,
                    Ins::Store {
                        rt: written_tag,
                        rn: tag_dest,
                        offset: tag,
                        size: 4,
                        mode: Addressing::Offset,
                        simd: false,
                    },
                ) = *code.get(tag_index)?
                else {
                    return None;
                };
                if tag_dest != output || tag_register.is_some_and(|reg| reg != written_tag) {
                    return None;
                }
                let (
                    _,
                    Ins::Store {
                        rt: value,
                        rn: dest,
                        offset: to,
                        size: 4,
                        mode: Addressing::Offset,
                        simd: true,
                    },
                ) = *code.get(tag_index + 1)?
                else {
                    return None;
                };
                (value == rt && dest == output && to == tag + 4)
                    .then(|| Some((usize::try_from(offset).ok()?, usize::try_from(to).ok()?, 4)))?
            }
            _ => None,
        })
        .collect()
}
fn is_xmm_move(ins: &Instruction) -> bool {
    matches!(
        ins.mnemonic(),
        Mnemonic::Movups | Mnemonic::Movdqu | Mnemonic::Movdqa | Mnemonic::Movaps
    )
}

fn copied_shared_string(code: &[Instruction], input: Register, output: Register, source: usize) -> Option<usize> {
    let mut found = BTreeSet::new();
    for (index, load) in code.iter().enumerate() {
        if !is_xmm_move(load)
            || load.op0_kind() != OpKind::Register
            || load.op1_kind() != OpKind::Memory
            || load.memory_base() != input
            || load.memory_index() != Register::None
            || load.memory_size().size() != 16
            || load.memory_displacement64() as usize != source
        {
            continue;
        }
        let xmm = load.op0_register();
        let mut head = None;
        let mut tail_reg = None;
        let mut tail = None;
        for insn in code.iter().skip(index + 1).take(24) {
            if insn.mnemonic() == Mnemonic::Call {
                break;
            }
            if is_xmm_move(insn)
                && insn.op0_kind() == OpKind::Memory
                && insn.memory_base() == output
                && insn.memory_index() == Register::None
                && insn.op1_register() == xmm
                && insn.memory_size().size() == 16
            {
                head = Some(insn.memory_displacement64() as usize);
            }
            if insn.mnemonic() == Mnemonic::Mov
                && insn.op0_kind() == OpKind::Register
                && insn.op1_kind() == OpKind::Memory
                && insn.memory_base() == input
                && insn.memory_index() == Register::None
                && insn.memory_displacement64() as usize == source + 16
                && insn.memory_size().size() == 8
            {
                tail_reg = Some(insn.op0_register());
            }
            if let Some(reg) = tail_reg
                && insn.mnemonic() == Mnemonic::Mov
                && insn.op0_kind() == OpKind::Memory
                && insn.memory_base() == output
                && insn.memory_index() == Register::None
                && insn.op1_register() == reg
                && insn.memory_size().size() == 8
            {
                tail = Some(insn.memory_displacement64() as usize);
            }
        }
        if let (Some(head), Some(tail)) = (head, tail)
            && tail == head + 16
        {
            found.insert(head);
        }
    }
    found.pop_first().filter(|_| found.is_empty())
}

/// A 24-byte copy that addresses both sides with `lea reg, [base+offset]` before the moves.
fn volatile_xmm(reg: Register) -> bool {
    matches!(
        reg,
        Register::XMM0 | Register::XMM1 | Register::XMM2 | Register::XMM3 | Register::XMM4 | Register::XMM5
    )
}

fn volatile_gpr(reg: Register) -> bool {
    matches!(
        reg,
        Register::RAX | Register::RCX | Register::RDX | Register::R8 | Register::R9 | Register::R10 | Register::R11
    )
}

fn copied_shared_string_lea(code: &[Instruction], input: Register, output: Register, source: usize) -> Option<usize> {
    let mut found = BTreeSet::new();
    for (index, lea) in code.iter().enumerate() {
        if lea.mnemonic() != Mnemonic::Lea
            || lea.op0_kind() != OpKind::Register
            || lea.memory_base() != input
            || lea.memory_index() != Register::None
            || lea.memory_displacement64() as usize != source
        {
            continue;
        }
        let src = lea.op0_register();
        let mut head = None;
        let mut tail = None;
        let mut slots: BTreeMap<i64, u8> = BTreeMap::new();
        let mut dest_reg: Option<(Register, usize)> = None;
        let mut head_dest = None;
        let mut tail_dest = None;
        let mut calls = 0u8;
        for insn in code.iter().skip(index + 1).take(48) {
            if insn.mnemonic() == Mnemonic::Call {
                calls += 1;
                if calls > 1 {
                    break;
                }
                if head.is_some_and(volatile_xmm) {
                    head = None;
                }
                if tail.is_some_and(volatile_gpr) {
                    tail = None;
                }
                if dest_reg.is_some_and(|(reg, _)| volatile_gpr(reg)) {
                    dest_reg = None;
                }
                continue;
            }
            let rbp = |ins: &Instruction| ins.memory_base() == Register::RBP && ins.memory_index() == Register::None;
            let _tracked = if is_xmm_move(insn)
                && insn.op0_kind() == OpKind::Register
                && insn.op1_kind() == OpKind::Memory
                && insn.memory_index() == Register::None
                && insn.memory_size().size() == 16
                && insn.memory_base() == src
                && insn.memory_displacement64() == 0
            {
                head = Some(insn.op0_register());
                true
            } else if insn.mnemonic() == Mnemonic::Mov
                && insn.op0_kind() == OpKind::Register
                && insn.op1_kind() == OpKind::Memory
                && insn.memory_index() == Register::None
                && insn.memory_size().size() == 8
                && insn.memory_base() == src
                && insn.memory_displacement64() == 16
            {
                tail = Some(insn.op0_register());
                true
            } else if is_xmm_move(insn)
                && insn.op0_kind() == OpKind::Memory
                && rbp(insn)
                && head.is_some_and(|reg| insn.op1_register() == reg)
            {
                slots.insert(insn.memory_displacement64() as i64, 1);
                true
            } else if insn.mnemonic() == Mnemonic::Mov
                && insn.op0_kind() == OpKind::Memory
                && rbp(insn)
                && tail.is_some_and(|reg| insn.op1_register() == reg)
            {
                slots.insert(insn.memory_displacement64() as i64, 2);
                true
            } else if is_xmm_move(insn)
                && insn.op0_kind() == OpKind::Register
                && insn.op1_kind() == OpKind::Memory
                && rbp(insn)
                && slots.get(&(insn.memory_displacement64() as i64)) == Some(&1)
            {
                head = Some(insn.op0_register());
                true
            } else if insn.mnemonic() == Mnemonic::Mov
                && insn.op0_kind() == OpKind::Register
                && insn.op1_kind() == OpKind::Memory
                && rbp(insn)
                && insn.memory_size().size() == 8
                && slots.get(&(insn.memory_displacement64() as i64)) == Some(&2)
            {
                tail = Some(insn.op0_register());
                true
            } else if insn.mnemonic() == Mnemonic::Lea
                && insn.op0_kind() == OpKind::Register
                && insn.memory_base() == output
                && insn.memory_index() == Register::None
            {
                dest_reg = Some((insn.op0_register(), insn.memory_displacement64() as usize));
                true
            } else if let Some((dest, offset)) = dest_reg
                && is_xmm_move(insn)
                && insn.op0_kind() == OpKind::Memory
                && insn.memory_base() == dest
                && insn.memory_index() == Register::None
                && insn.memory_displacement64() == 0
                && insn.memory_size().size() == 16
                && head.is_some_and(|reg| insn.op1_register() == reg)
            {
                head_dest = Some(offset);
                true
            } else if let Some((dest, offset)) = dest_reg
                && insn.mnemonic() == Mnemonic::Mov
                && insn.op0_kind() == OpKind::Memory
                && insn.memory_base() == dest
                && insn.memory_index() == Register::None
                && insn.memory_displacement64() == 16
                && insn.memory_size().size() == 8
                && tail.is_some_and(|reg| insn.op1_register() == reg)
            {
                tail_dest = Some(offset);
                true
            } else {
                false
            };
            if insn.op0_kind() == OpKind::Register {
                let written = insn.op0_register();
                let defined_head = head == Some(written) && is_xmm_move(insn) && insn.op1_kind() == OpKind::Memory;
                let defined_tail =
                    tail == Some(written) && insn.mnemonic() == Mnemonic::Mov && insn.op1_kind() == OpKind::Memory;
                if head == Some(written) && !defined_head {
                    head = None;
                }
                if tail == Some(written) && !defined_tail {
                    tail = None;
                }
            }
            if let (Some(copied_head), Some(copied_tail)) = (head_dest, tail_dest)
                && copied_head == copied_tail
            {
                found.insert(copied_head);
                break;
            }
        }
    }
    found.pop_first().filter(|_| found.is_empty())
}

fn callee_saved(reg: Register) -> bool {
    matches!(
        reg,
        Register::RBX
            | Register::RBP
            | Register::RSI
            | Register::RDI
            | Register::R12
            | Register::R13
            | Register::R14
            | Register::R15
    )
}

/// The register that still holds `argument` after the prologue. Callee-saved copies win, including a
/// reload from the stack slot where the prologue spilled the argument.
fn saved_argument(body: &[Instruction], argument: Register) -> Register {
    let mut slot = None;
    let mut volatile = None;
    for insn in body.iter().take(40) {
        if insn.mnemonic() == Mnemonic::Mov
            && insn.op0_kind() == OpKind::Memory
            && insn.memory_base() == Register::RBP
            && insn.memory_index() == Register::None
            && insn.op1_kind() == OpKind::Register
            && insn.op1_register() == argument
        {
            slot = Some(insn.memory_displacement64());
        }
        if insn.mnemonic() == Mnemonic::Mov && insn.op0_kind() == OpKind::Register {
            let from_argument = insn.op1_kind() == OpKind::Register && insn.op1_register() == argument;
            let from_slot = slot.is_some_and(|disp| {
                insn.op1_kind() == OpKind::Memory
                    && insn.memory_base() == Register::RBP
                    && insn.memory_index() == Register::None
                    && insn.memory_displacement64() == disp
            });
            if from_argument || from_slot {
                let reg = insn.op0_register();
                if callee_saved(reg) {
                    return reg;
                }
                volatile = Some(reg);
            }
        }
    }
    volatile.unwrap_or(argument)
}

fn register_copied_from(code: &[Instruction], before: usize, register: Register, source: Register) -> bool {
    if register == source {
        return true;
    }
    code[..before]
        .iter()
        .rev()
        .take(8)
        .find_map(|insn| {
            if insn.mnemonic() == Mnemonic::Call {
                return Some(false);
            }
            if insn.op0_kind() != OpKind::Register || insn.op0_register() != register {
                return None;
            }
            Some(
                insn.mnemonic() == Mnemonic::Mov
                    && insn.op1_kind() == OpKind::Register
                    && insn.op1_register() == source,
            )
        })
        .unwrap_or(false)
}

fn separate_font_slot(family: usize, background: usize, opacity: usize) -> bool {
    // The solid fill writes a tag and RGBA, opacity writes a tag and f32.
    let Some(end) = family.checked_add(24) else {
        return false;
    };
    (end <= background || family >= background.saturating_add(24))
        && (end <= opacity || family >= opacity.saturating_add(8))
}

#[test]
fn computed_fonts_cannot_overwrite_the_solid_fill_or_opacity() {
    assert!(separate_font_slot(24, 0, 48));
    assert!(!separate_font_slot(23, 0, 48));
    assert!(!separate_font_slot(25, 0, 48));
    assert!(!separate_font_slot(55, 0, 48));
    assert!(!separate_font_slot(usize::MAX, 0, 48));
}

fn copied_font_family(
    image: &Image,
    code: &[Instruction],
    input: Register,
    output: Register,
    field: usize,
) -> Option<usize> {
    let mut at_field = BTreeSet::new();
    let mut at_payload = BTreeSet::new();
    let consider = |into: &mut BTreeSet<usize>, body: &[Instruction], input, output, source: usize| {
        if let Some(dest) = copied_shared_string(body, input, output, source)
            .or_else(|| copied_shared_string_lea(body, input, output, source))
        {
            into.insert(dest);
        }
    };
    consider(&mut at_field, code, input, output, field);
    consider(&mut at_payload, code, input, output, field + 8);
    let [out_arg, in_arg, ..] = abi(image).0;
    for (at, call) in code.iter().enumerate() {
        if call.mnemonic() != Mnemonic::Call
            || !register_copied_from(code, at, out_arg, output)
            || !register_copied_from(code, at, in_arg, input)
        {
            continue;
        }
        let Some(body) = call_target(image, call).and_then(|entry| x64_function(image, entry)) else {
            continue;
        };
        let helper_in = saved_argument(&body, in_arg);
        let helper_out = saved_argument(&body, out_arg);
        consider(&mut at_field, &body, helper_in, helper_out, field);
        consider(&mut at_payload, &body, helper_in, helper_out, field + 8);
    }
    match (at_field.len(), at_payload.len()) {
        (1, 0) => at_field.pop_first(),
        (0, 1) => at_payload.pop_first(),
        _ => None,
    }
}

fn text_fields(
    image: &Image,
    code: &[iced_x86::Instruction],
    input: iced_x86::Register,
    output: iced_x86::Register,
    layout: &Layout,
) -> Option<TextComputedFields> {
    let colour = layout.text_color;
    let [out_arg, in_arg, ..] = abi(image).0;
    let mut fields = BTreeSet::new();
    for args in code.windows(3) {
        let [dst, src, call] = args else { continue };
        if dst.mnemonic() != Mnemonic::Mov
            || dst.op0_register() != out_arg
            || dst.op1_register() != output
            || src.mnemonic() != Mnemonic::Mov
            || src.op0_register() != in_arg
            || src.op1_register() != input
        {
            continue;
        }
        let Some(body) = call_target(image, call).and_then(|entry| x64_function(image, entry)) else {
            continue;
        };
        for ops in body.windows(7).take(24) {
            let [src, dst, test, skip, tag, load, store] = ops else {
                continue;
            };
            if src.mnemonic() == Mnemonic::Mov
                && src.op1_register() == in_arg
                && dst.mnemonic() == Mnemonic::Mov
                && dst.op1_register() == out_arg
                && test.mnemonic() == Mnemonic::Cmp
                && test.memory_base() == in_arg
                && test.memory_displacement64() as usize == colour
                && test.op1_kind() == OpKind::Immediate8to32
                && test.immediate8to32() == 1
                && skip.mnemonic() == Mnemonic::Jne
                && skip.near_branch_target() == store.next_ip()
                && tag.mnemonic() == Mnemonic::Mov
                && tag.memory_base() == dst.op0_register()
                && tag.op1_kind() == OpKind::Immediate32
                && tag.immediate32() == 1
                && load.mnemonic() == Mnemonic::Movups
                && load.memory_base() == src.op0_register()
                && load.memory_displacement64() as usize == colour + 4
                && store.mnemonic() == Mnemonic::Movups
                && store.memory_base() == dst.op0_register()
                && store.op1_register() == load.op0_register()
                && store.memory_displacement64() == tag.memory_displacement64() + 4
                && [test, tag, load, store]
                    .iter()
                    .all(|i| i.memory_index() == Register::None)
            {
                let src_reg = src.op0_register();
                let dst_reg = dst.op0_register();
                let scalar = |offset, is_size| {
                    body.windows(4).find_map(|ops| {
                        let [skip, load, tag, store] = ops else { return None };
                        if skip.mnemonic() != if is_size { Mnemonic::Je } else { Mnemonic::Jne }
                            || skip.near_branch_target() != store.next_ip()
                            || load.mnemonic() != Mnemonic::Movss
                            || load.memory_base() != src_reg
                            || load.memory_displacement64() as usize != offset + 4
                            || tag.mnemonic() != Mnemonic::Mov
                            || tag.memory_base() != dst_reg
                            || store.mnemonic() != Mnemonic::Movss
                            || store.memory_base() != dst_reg
                            || store.op1_register() != load.op0_register()
                            || store.memory_displacement64() != tag.memory_displacement64() + 4
                            || [load, tag, store].iter().any(|i| i.memory_index() != Register::None)
                        {
                            return None;
                        }
                        let check = body.iter().position(|ins| ins.next_ip() == skip.ip())?;
                        let comparison = body.get(check)?;
                        if comparison.mnemonic() != Mnemonic::Cmp || comparison.op1_kind() != OpKind::Immediate8to32 {
                            return None;
                        }
                        let valid = if is_size {
                            let discr = body.get(check.checked_sub(1)?)?;
                            comparison.immediate8to32() == 2
                                && discr.mnemonic() == Mnemonic::Mov
                                && discr.memory_base() == src_reg
                                && discr.memory_displacement64() as usize == offset
                                && discr.op0_register() == comparison.op0_register()
                                && tag.op1_register() == comparison.op0_register()
                        } else {
                            comparison.immediate8to32() == 1
                                && comparison.memory_base() == src_reg
                                && comparison.memory_displacement64() as usize == offset
                                && tag.op1_kind() == OpKind::Immediate32
                                && tag.immediate32() == 1
                        };
                        valid.then_some(tag.memory_displacement64() as usize)
                    })
                };
                let definite_length = |offset: usize| {
                    body.windows(4).find_map(|ops| {
                        let [cmp, skip, load, store] = ops else { return None };
                        if cmp.mnemonic() == Mnemonic::Cmp
                            && cmp.op0_kind() == OpKind::Memory
                            && cmp.memory_base() == src_reg
                            && cmp.memory_index() == Register::None
                            && cmp.memory_displacement64() as usize == offset
                            && cmp.op1_kind() == OpKind::Immediate8to32
                            && cmp.immediate8to32() == -1
                            && skip.mnemonic() == Mnemonic::Je
                            && skip.near_branch_target() == store.next_ip()
                            && load.mnemonic() == Mnemonic::Mov
                            && load.op0_kind() == OpKind::Register
                            && load.op1_kind() == OpKind::Memory
                            && load.memory_base() == src_reg
                            && load.memory_index() == Register::None
                            && load.memory_displacement64() as usize == offset
                            && load.memory_size().size() == 8
                            && store.mnemonic() == Mnemonic::Mov
                            && store.op0_kind() == OpKind::Memory
                            && store.memory_base() == dst_reg
                            && store.memory_index() == Register::None
                            && store.op1_register() == load.op0_register()
                            && store.memory_size().size() == 8
                        {
                            Some(store.memory_displacement64() as usize)
                        } else {
                            None
                        }
                    })
                };
                let enum_byte = |offset: usize| {
                    body.windows(4).find_map(|ops| {
                        let [load, cmp, skip, store] = ops else { return None };
                        if load.mnemonic() == Mnemonic::Movzx
                            && load.op0_register() == Register::EAX
                            && load.op1_kind() == OpKind::Memory
                            && load.memory_size().size() == 1
                            && load.memory_base() == src_reg
                            && load.memory_index() == Register::None
                            && load.memory_displacement64() as usize == offset
                            && cmp.mnemonic() == Mnemonic::Cmp
                            && cmp.op0_register() == Register::AL
                            && cmp.op1_kind() == OpKind::Immediate8
                            && cmp.immediate8() == u8::MAX
                            && skip.mnemonic() == Mnemonic::Je
                            && skip.near_branch_target() == store.next_ip()
                            && store.mnemonic() == Mnemonic::Mov
                            && store.op0_kind() == OpKind::Memory
                            && store.memory_base() == dst_reg
                            && store.memory_index() == Register::None
                            && store.op1_register() == Register::AL
                        {
                            Some(store.memory_displacement64() as usize)
                        } else {
                            None
                        }
                    })
                };
                fields.insert(TextComputedFields {
                    foreground: Some(tag.memory_displacement64() as usize),
                    font_size: scalar(layout.font_size, true),
                    font_weight: scalar(layout.font_weight, false),
                    font_style: layout.font_style.and_then(enum_byte),
                    line_height: definite_length(layout.line_height).or_else(|| scalar(layout.line_height, true)),
                    letter_spacing: layout
                        .letter_spacing
                        .and_then(|offset| scalar(offset, true).or_else(|| definite_length(offset))),
                });
            }
        }
    }
    (fields.len() == 1).then(|| *fields.first().unwrap())
}

#[test]
#[ignore]
fn diagnose_computed_font_family() {
    let Some((_memory, image)) = crate::utils::image::testing::load("EQUICORD_TEST_PE") else {
        println!("EQUICORD_TEST_PE not set, skipping");
        return;
    };
    let basics = super::locate::basics(&image).expect("basics");
    let resolver = super::surface_resolver::locate(&image, &basics).expect("resolver");
    let layout = Layout::resolve(&image).expect("layout");
    let fields = ComputedFields::locate(&image, resolver.refine, &layout).expect("computed fields");
    println!(
        "refinement font_family {:?} computed {:?}, font_style {:?} -> {:?}, line_height {} -> {:?}, letter_spacing {:?} -> {:?}",
        layout.font_family,
        fields.font_family,
        layout.font_style,
        fields.font_style,
        layout.line_height,
        fields.line_height,
        layout.letter_spacing,
        fields.letter_spacing
    );
    assert!(fields.font_family.is_some(), "computed font family was not copied");
}

#[test]
fn locates_computed_text_fields() {
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let basics = super::locate::basics(&image).unwrap_or_else(|error| panic!("{variable}: {error}"));
        let resolver =
            super::surface_resolver::locate(&image, &basics).unwrap_or_else(|error| panic!("{variable}: {error}"));
        let layout = Layout::resolve(&image).unwrap_or_else(|error| panic!("{variable}: {error}"));
        let fields = ComputedFields::locate(&image, resolver.refine, &layout)
            .unwrap_or_else(|| panic!("{variable}: computed fields unavailable"));
        assert!(fields.font_size.is_some(), "{variable}: font_size");
        assert!(fields.font_weight.is_some(), "{variable}: font_weight");
        assert!(fields.font_family.is_some(), "{variable}: font_family");
        assert!(fields.font_style.is_some(), "{variable}: font_style");
        assert!(fields.line_height.is_some(), "{variable}: line_height");
    }
}

#[test]
fn locates_the_native_box_shadow_vector() {
    use super::surface_style::NativeShadow;
    use std::mem::offset_of;
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let basics = super::locate::basics(&image).unwrap_or_else(|error| panic!("{variable}: {error}"));
        let resolver =
            super::surface_resolver::locate(&image, &basics).unwrap_or_else(|error| panic!("{variable}: {error}"));
        let layout = Layout::resolve(&image).unwrap_or_else(|error| panic!("{variable}: {error}"));
        let shadows = ComputedFields::locate(&image, resolver.refine, &layout)
            .and_then(|fields| fields.box_shadow)
            .unwrap_or_else(|| panic!("{variable}: native box shadow vector unavailable"));
        assert_ne!(shadows.allocate, shadows.release, "{variable}");

        let name = image.find(b"BoxShadow color offset");
        let [formatter] = name[..] else {
            panic!("{variable}: BoxShadow formatter name");
        };
        let mut sites = image
            .lea_refs(formatter)
            .into_iter()
            .filter_map(|site| image.function_bounds(site));
        let (start, end) = sites.next().expect("BoxShadow formatter");
        assert!(sites.next().is_none(), "{variable}: one BoxShadow formatter");
        let fields: BTreeSet<usize> = if image.arm64 {
            let code = decode_arm64(&image, start, end - start).unwrap();
            let this = code.iter().find_map(|&(_, ins)| match ins {
                Ins::Load {
                    rt,
                    rn: 0,
                    offset: 0,
                    size: 8,
                    ..
                } => Some(rt),
                _ => None,
            });
            code.iter()
                .filter_map(|&(_, ins)| match ins {
                    Ins::Add {
                        rn, imm, flags: false, ..
                    } if Some(rn) == this => usize::try_from(imm).ok(),
                    _ => None,
                })
                .collect()
        } else {
            let code = x64_function(&image, start).unwrap();
            let this = code.iter().find_map(|ins| {
                (ins.mnemonic() == Mnemonic::Mov
                    && ins.op1_kind() == OpKind::Memory
                    && ins.memory_base() == abi(&image).0[0]
                    && ins.memory_displacement64() == 0)
                    .then(|| ins.op0_register())
            });
            code.iter()
                .filter(|ins| ins.mnemonic() == Mnemonic::Lea && Some(ins.memory_base()) == this)
                .map(|ins| ins.memory_displacement64() as usize)
                .collect()
        };
        assert_eq!(
            fields,
            BTreeSet::from([
                offset_of!(NativeShadow, offset),
                offset_of!(NativeShadow, blur),
                offset_of!(NativeShadow, spread),
                offset_of!(NativeShadow, inset),
            ]),
            "{variable}: BoxShadow fields"
        );

        let mut pins = crate::utils::pins::Pins::open(&image, "surface.box_shadow");
        pins.pin("refinement_offset", layout.box_shadow.map(crate::utils::pins::Offset));
        pins.pin("style_offset", crate::utils::pins::Offset(shadows.offset));
        pins.address("allocate", shadows.allocate);
        pins.address("release", shadows.release);
    }
}
