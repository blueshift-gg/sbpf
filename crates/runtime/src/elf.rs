use {
    crate::errors::{RuntimeError, RuntimeResult},
    either::Either,
    sbpf_common::{inst_param::Number, instruction::Instruction, opcode::Opcode},
    sbpf_disassembler::{
        program::{Disassembly, Parsed, Program},
        rodata::RodataSection,
    },
    sbpf_vm::memory::Memory,
};

/// Parse an ELF binary and return instructions, rodata, and entrypoint.
pub fn load_elf(elf_bytes: &[u8]) -> RuntimeResult<(Vec<Instruction>, Vec<u8>, usize)> {
    let program = Program::from_bytes(elf_bytes)
        .map_err(|e| RuntimeError::ElfParseError(format!("{:?}", e)))?;

    let Disassembly {
        instructions,
        rodata: rodata_section,
        entrypoint: entrypoint_idx,
        ..
    } = program
        .to_ixs()
        .and_then(Parsed::into_strict)
        .map_err(|e| RuntimeError::ElfParseError(format!("{:?}", e)))?;
    let entrypoint = entrypoint_idx.unwrap_or(0);

    // into_strict fails on any decode error, so every entry is an instruction.
    let mut instructions: Vec<Instruction> = instructions
        .into_iter()
        .map(|ix| ix.expect_left("strict disassembly contains no decode errors"))
        .collect();

    // r11 decodes (sbpf-linker rewrites LLVM's r11 stack arguments), but only
    // r0-r10 exist when the program runs.
    if let Some(n) = instructions
        .iter()
        .flat_map(|ix| [ix.dst.as_ref(), ix.src.as_ref()])
        .flatten()
        .map(|reg| reg.n)
        .find(|&n| n > 10)
    {
        return Err(RuntimeError::ElfParseError(format!(
            "invalid register: r{n}"
        )));
    }

    let mut rodata = rodata_section
        .as_ref()
        .map(|s| s.data.clone())
        .unwrap_or_default();

    if let Some(ref section) = rodata_section {
        apply_relocations(&mut instructions, &mut rodata, section);
    }

    Ok((instructions, rodata, entrypoint))
}

/// Apply all relocations.
fn apply_relocations(instructions: &mut [Instruction], rodata: &mut [u8], section: &RodataSection) {
    let elf_base = section.base_address;
    let elf_end = elf_base + section.data.len() as u64;

    // 1. Relocate lddw immediates that reference rodata addresses (for v0 only).
    if elf_base != Memory::RODATA_START {
        for ix in instructions.iter_mut() {
            if ix.opcode == Opcode::Lddw
                && let Some(Either::Right(Number::Int(imm))) = &ix.imm
            {
                let addr = *imm as u64;
                if addr >= elf_base && addr < elf_end {
                    ix.imm = Some(Either::Right(Number::Int(
                        (Memory::RODATA_START + addr - elf_base) as i64,
                    )));
                }
            }
        }
    }

    // 2. Apply data relocations.
    for &offset in &section.data_relocations {
        if offset + 8 <= rodata.len() {
            let ptr = u64::from_le_bytes(rodata[offset..offset + 8].try_into().unwrap()) >> 32;
            if ptr >= elf_base && ptr < elf_end {
                let relocated = Memory::RODATA_START + (ptr - elf_base);
                rodata[offset..offset + 8].copy_from_slice(&relocated.to_le_bytes());
            }
        }
    }

    // 3. Apply text relocations.
    for &(offset, ix_idx) in &section.text_relocations {
        if offset + 8 <= rodata.len() {
            rodata[offset..offset + 8].copy_from_slice(&(ix_idx as u64).to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use {super::*, sbpf_disassembler::program::Program, std::path::PathBuf};

    fn escrow_elf() -> Vec<u8> {
        std::fs::read(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/libupstream_pinocchio_escrow.so"),
        )
        .unwrap()
    }

    #[test]
    fn load_elf_rejects_registers_above_r10() {
        let mut elf = escrow_elf();
        assert!(load_elf(&elf).is_ok());

        let text = Program::from_bytes(&elf)
            .unwrap()
            .section_header_entries
            .into_iter()
            .find(|s| s.label == ".text\0")
            .unwrap();
        // first `mov64 dst, imm` in .text, dst set to r11
        let mov = (0..text.data.len())
            .step_by(8)
            .find(|&i| text.data[i] == 0xb7)
            .unwrap();
        elf[text.offset + mov + 1] = (elf[text.offset + mov + 1] & 0xf0) | 11;

        match load_elf(&elf) {
            Err(RuntimeError::ElfParseError(e)) => assert_eq!(e, "invalid register: r11"),
            other => panic!("expected invalid register, got {:?}", other.map(|_| ())),
        }
    }
}
