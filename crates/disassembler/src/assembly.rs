use {
    crate::{errors::DisassemblerError, program::Disassembly},
    either::Either,
    sbpf_common::{inst_param::Number, instruction::AsmFormat, opcode::Opcode},
    std::collections::{HashMap, HashSet},
};

pub(crate) fn render_asm(
    disassembly: Disassembly,
    entrypoint_offset: Option<u64>,
    text: &[u8],
    format: AsmFormat,
    raw: bool,
) -> Result<String, DisassemblerError> {
    let mut output = String::new();

    let print_error = |output: &mut String, indent: &str, e: &DisassemblerError| {
        if let DisassemblerError::BytecodeError { error, span } = e
            && let Some(opcode) = text.get(span.start / 8 * 8)
        {
            output.push_str(&format!(
                "{indent}// 0x{opcode:02x} is skipped due to error: {error}\n"
            ));
        } else {
            output.push_str(&format!("{indent}// skipped due to error: {e}\n"));
        }
    };

    if raw {
        for ix in &disassembly.instructions {
            match ix {
                Either::Left(ix) => output.push_str(&format!("{}\n", ix.to_asm(format)?)),
                Either::Right(e) => print_error(&mut output, "", e),
            }
        }
    } else {
        let mut ixs = disassembly.instructions;
        let rodata = disassembly.rodata;

        // Build position map
        let positions: Vec<u64> = ixs
            .iter()
            .scan(0u64, |pos, ix| {
                let current = *pos;
                *pos += match ix {
                    Either::Left(ix) => ix.get_size(),
                    Either::Right(_) => 8,
                };
                Some(current)
            })
            .collect();

        // Collect all target positions
        let mut jmp_targets: HashSet<u64> = HashSet::new();
        let mut fn_targets: HashSet<u64> = HashSet::new();
        for (idx, ix) in ixs.iter().enumerate() {
            let Either::Left(ix) = ix else { continue };
            if ix.is_jump()
                && let Some(Either::Right(off)) = &ix.off
            {
                let target_idx = (idx as i64 + 1 + *off as i64) as usize;
                if let Some(&target_pos) = positions.get(target_idx) {
                    jmp_targets.insert(target_pos);
                }
            }

            if ix.opcode == Opcode::Call
                && let Some(Either::Right(Number::Int(imm))) = &ix.imm
            {
                let target_idx = (idx as i64 + 1 + *imm) as usize;
                if let Some(&target_pos) = positions.get(target_idx) {
                    fn_targets.insert(target_pos);
                }
            }

            if disassembly.code_refs.contains(&idx)
                && let Some(Either::Right(Number::Int(target_idx))) = &ix.imm
                && let Some(&target_pos) = positions.get(*target_idx as usize)
            {
                fn_targets.insert(target_pos);
            }
        }

        // Collect all rodata relocation labels.
        let mut rodata_relocation_labels = HashMap::new();
        if let Some(rodata) = &rodata {
            for &offset in &rodata.data_relocations {
                let target =
                    u64::from_le_bytes(rodata.data[offset..offset + 8].try_into().unwrap()) >> 32;
                if let Some(label) = rodata.get_label(target) {
                    rodata_relocation_labels.insert(offset, label.to_string());
                }
            }
            for &(offset, target_idx) in &rodata.text_relocations {
                if let Some(&target_pos) = positions.get(target_idx) {
                    fn_targets.insert(target_pos);
                    let label = if entrypoint_offset == Some(target_pos) {
                        "entrypoint".to_string()
                    } else {
                        format!("fn_{:04x}", target_pos)
                    };
                    rodata_relocation_labels.insert(offset, label);
                }
            }
        }

        // Output .globl entrypoint directive at the top
        output.push_str(".globl entrypoint\n");

        let mut in_labeled_block = false;
        for (idx, ix) in ixs.iter_mut().enumerate() {
            let pos = positions[idx];
            let is_fn_target = fn_targets.contains(&pos);
            let is_jmp_target = jmp_targets.contains(&pos);
            let is_entrypoint = entrypoint_offset == Some(pos);

            // Output labels if this position is a target or entrypoint
            if is_fn_target || is_jmp_target || is_entrypoint {
                output.push('\n');
                if is_entrypoint {
                    output.push_str("entrypoint:\n");
                }
                if is_fn_target && !is_entrypoint {
                    output.push_str(&format!("fn_{:04x}:\n", pos));
                }
                if is_jmp_target {
                    output.push_str(&format!("jmp_{:04x}:\n", pos));
                }
                in_labeled_block = true;
            }

            // Indent instructions under labels
            let indent = if in_labeled_block { "  " } else { "" };

            let ix = match ix {
                Either::Left(ix) => ix,
                Either::Right(e) => {
                    print_error(&mut output, indent, e);
                    continue;
                }
            };

            // Replace numeric values with labels for display.
            if ix.is_jump()
                && let Some(Either::Right(off)) = &ix.off
            {
                let target_idx = (idx as i64 + 1 + *off as i64) as usize;
                if let Some(&target_pos) = positions.get(target_idx) {
                    ix.off = Some(Either::Left(format!("jmp_{:04x}", target_pos)));
                }
            }

            if ix.opcode == Opcode::Call
                && let Some(Either::Right(Number::Int(imm))) = &ix.imm
            {
                let target_idx = (idx as i64 + 1 + *imm) as usize;
                if let Some(&target_pos) = positions.get(target_idx) {
                    let label = if entrypoint_offset == Some(target_pos) {
                        "entrypoint".to_string()
                    } else {
                        format!("fn_{:04x}", target_pos)
                    };
                    ix.imm = Some(Either::Left(label));
                }
            }

            if ix.opcode == Opcode::Lddw
                && let Some(Either::Right(Number::Int(imm))) = &ix.imm
            {
                // A .text address was turned into an instruction index, so
                // print the function label rather than the index.
                if disassembly.code_refs.contains(&idx) {
                    if let Some(&target_pos) = positions.get(*imm as usize) {
                        let label = if entrypoint_offset == Some(target_pos) {
                            "entrypoint".to_string()
                        } else {
                            format!("fn_{:04x}", target_pos)
                        };
                        ix.imm = Some(Either::Left(label));
                    }
                } else if let Some(rodata) = &rodata
                    && let Some(label) = rodata.get_label(*imm as u64)
                {
                    ix.imm = Some(Either::Left(label.to_string()));
                }
            }

            output.push_str(&format!("{}{}\n", indent, ix.to_asm(format)?));
        }

        // Output rodata section if present
        if let Some(rodata) = rodata
            && rodata.has_items()
        {
            output.push('\n');
            output.push_str(&rodata.to_asm(&rodata_relocation_labels));
        }
    }

    Ok(output)
}
