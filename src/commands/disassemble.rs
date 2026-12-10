use {
    anyhow::{Error, Result},
    clap::Args,
    either::Either,
    sbpf_common::{inst_param::Number, instruction::AsmFormat, opcode::Opcode},
    sbpf_disassembler::{
        errors::DisassemblerError,
        program::{Disassembly, Program},
    },
    std::{
        collections::{HashMap, HashSet},
        fs::{self, File},
        io::Read,
        path::PathBuf,
    },
};

#[derive(Args)]
pub struct DisassembleArgs {
    #[arg(help = "Path to the ELF file (.so) to disassemble")]
    pub filepath: PathBuf,
    #[arg(short, long, help = "Output full JSON debug information")]
    pub debug: bool,
    #[arg(
        short,
        long,
        default_value = "default",
        help = "Assembly format: 'default' or 'llvm'"
    )]
    pub format: String,
    #[arg(
        short,
        long,
        help = "Output raw instructions without labels or formatting"
    )]
    pub raw: bool,

    #[arg(short, long, help = "Emit the input program's disassembly to a file")]
    pub emit: bool,
}

pub fn disassemble(args: DisassembleArgs) -> Result<(), Error> {
    let mut file = File::open(&args.filepath)?;
    let mut b = vec![];
    file.read_to_end(&mut b)?;

    let program = match Program::from_bytes(b.as_ref()) {
        Ok(program) => program,
        Err(errors) => {
            report(&errors);
            anyhow::bail!("failed to parse ELF file");
        }
    };

    let format = match args.format.as_str() {
        "default" => AsmFormat::Default,
        "llvm" => AsmFormat::Llvm,
        other => anyhow::bail!("unknown format '{}', expected 'default' or 'llvm'", other),
    };

    if args.debug {
        print!("{}", serde_json::to_string_pretty(&program)?);
        return Ok(());
    }

    let entrypoint_offset = program.get_entrypoint_offset();
    // Keep the raw .text bytes to show the words that fail to decode.
    let text = program
        .section_header_entries
        .iter()
        .find(|e| e.label.eq(".text\0"))
        .map(|e| e.data.clone())
        .unwrap_or_default();
    let disassembled = match if args.raw {
        program.to_ixs_raw()
    } else {
        program.to_ixs()
    } {
        Ok(disassembled) => disassembled,
        Err(errors) => {
            report(&errors);
            anyhow::bail!("failed to disassemble");
        }
    };

    report(&disassembled.errors);

    if args.emit {
        let file_name = args
            .filepath
            .file_stem()
            .and_then(|name| name.to_str())
            .expect("we should have a file");

        let asm = render_asm(
            disassembled.value,
            entrypoint_offset,
            &text,
            format,
            args.raw,
        )?;

        let mut content = String::new();
        content.push_str(&format!(
            "# Generated with sbpf v{}\n# Generated on: {date}\n\n",
            env!("CARGO_PKG_VERSION"),
            date = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC")
        ));
        content.push_str(asm.as_str());

        fs::write(format!("{file_name}.s"), content)?;
    } else {
        print!(
            "{}",
            render_asm(
                disassembled.value,
                entrypoint_offset,
                &text,
                format,
                args.raw,
            )?
        );
    }

    Ok(())
}

fn render_asm(
    disassembly: Disassembly,
    entrypoint_offset: Option<u64>,
    text: &[u8],
    format: AsmFormat,
    raw: bool,
) -> Result<String, Error> {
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

fn report(errors: &[DisassemblerError]) {
    for e in errors {
        eprintln!("error: {e}")
    }
}

#[cfg(test)]
mod tests {
    use {super::*, hex_literal::hex};

    /// Chain to_ixs + render_asm
    fn disassemble_program(program: Program, format: AsmFormat, raw: bool) -> String {
        let entrypoint_offset = program.get_entrypoint_offset();
        let text = program
            .section_header_entries
            .iter()
            .find(|e| e.label.eq(".text\0"))
            .map(|e| e.data.clone())
            .unwrap_or_default();
        let disassembled = if raw {
            program.to_ixs_raw()
        } else {
            program.to_ixs()
        }
        .unwrap();
        render_asm(disassembled.value, entrypoint_offset, &text, format, raw).unwrap()
    }

    #[test]
    fn test_disassemble_with_skipped_word() {
        // `call` opcode at .text offset 16 corrupted to 0xff. The
        // undecodable word is marked with a comment where it sat and
        // decoding resumes at the next 8-byte boundary.
        let mut elf_bytes = hex!(
            "7f454c460201010000000000000000000300f7000100000000000000010000004000000000000000"
            "a8000000000000000300000040003800010040000300020001000000010000007800000000000000"
            "00000000010000000000000001000000200000000000000020000000000000000000000000000000"
            "180100000100000000000000000000008500000078312a5c9500000000000000002e74657874002e"
            "73000000000000000000000000000000000000000000000000000000000000000000000000000000"
            "00000000000000000000000000000000000000000000000000000000000000000100000001000000"
            "06000000000000007800000000000000780000000000000020000000000000000000000000000000"
            "04000000000000000000000000000000060000000300000000000000000000000000000000000000"
            "98000000000000000a00000000000000000000000000000001000000000000000000000000000000"
        )
        .to_vec();
        elf_bytes[0x88] = 0xff;

        let program = Program::from_bytes(&elf_bytes).unwrap();

        assert_eq!(
            disassemble_program(program, AsmFormat::Default, false),
            r#".globl entrypoint

entrypoint:
  lddw r1, 0x1
  // 0xff is skipped due to error: invalid opcode: 0xff
  exit
"#
        );
    }

    #[test]
    fn test_disassemble_with_invalid_header_field() {
        // A corrupted e_version (LE u32 at bytes 20..24) fails the parse
        // with a single header error; nothing is disassembled.
        let mut elf_bytes = hex!(
            "7f454c460201010000000000000000000300f7000100000000000000010000004000000000000000"
            "a8000000000000000300000040003800010040000300020001000000010000007800000000000000"
            "00000000010000000000000001000000200000000000000020000000000000000000000000000000"
            "180100000100000000000000000000008500000078312a5c9500000000000000002e74657874002e"
            "73000000000000000000000000000000000000000000000000000000000000000000000000000000"
            "00000000000000000000000000000000000000000000000000000000000000000100000001000000"
            "06000000000000007800000000000000780000000000000020000000000000000000000000000000"
            "04000000000000000000000000000000060000000300000000000000000000000000000000000000"
            "98000000000000000a00000000000000000000000000000001000000000000000000000000000000"
        )
        .to_vec();
        elf_bytes[20] = 0x02;

        let errors = Program::from_bytes(&elf_bytes).unwrap_err();
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn test_disassemble_with_labels() {
        // Test program with multiple jumps and internal calls:
        //
        // .globl entrypoint
        // entrypoint:
        //   call test_1
        //   ja jump_here
        //
        // jump_back:
        //   lddw r1, 0x1
        //   call sol_log_64_
        //   call test_1
        //   exit
        //
        // jump_here:
        //   lddw r1, 0x3
        //   call sol_log_64_
        //   call test_2
        //   ja jump_back
        //   exit
        //
        // test_1:
        //   lddw r1, 0x2
        //   call sol_log_64_
        //   exit
        //
        // test_2:
        //   lddw r1, 0x4
        //   call sol_log_64_
        //   exit
        let elf_bytes = hex!(
            "7f454c460201010000000000000000000300f70001000000e8000000000000004000000000000000"
            "0003000000000000000000004000380003004000070006000100000005000000e800000000000000"
            "e800000000000000e800000000000000a800000000000000a8000000000000000010000000000000"
            "0100000004000000300200000000000030020000000000003002000000000000a000000000000000"
            "a0000000000000000010000000000000020000000600000090010000000000009001000000000000"
            "9001000000000000a000000000000000a0000000000000000800000000000000851000000c000000"
            "05000500000000001801000001000000000000000000000085100000ffffffff8510000007000000"
            "95000000000000001801000003000000000000000000000085100000ffffffff8510000006000000"
            "0500f6ff0000000095000000000000001801000002000000000000000000000085100000ffffffff"
            "95000000000000001801000004000000000000000000000085100000ffffffff9500000000000000"
            "1e000000000000000400000000000000110000000000000090020000000000001200000000000000"
            "40000000000000001300000000000000100000000000000006000000000000003002000000000000"
            "0b000000000000001800000000000000050000000000000078020000000000000a00000000000000"
            "18000000000000001600000000000000000000000000000000000000000000000000000000000000"
            "0000000000000000000000000000000000000000000000000100000010000100e800000000000000"
            "00000000000000000c000000100000000000000000000000000000000000000000656e747279706f"
            "696e7400736f6c5f6c6f675f36345f0008010000000000000a000000020000003001000000000000"
            "0a0000000200000060010000000000000a0000000200000080010000000000000a00000002000000"
            "002e74657874002e64796e616d6963002e64796e73796d002e64796e737472002e72656c2e64796e"
            "002e7300000000000000000000000000000000000000000000000000000000000000000000000000"
            "00000000000000000000000000000000000000000000000000000000000000000100000001000000"
            "0600000000000000e800000000000000e800000000000000a8000000000000000000000000000000"
            "04000000000000000000000000000000070000000600000003000000000000009001000000000000"
            "9001000000000000a000000000000000040000000000000008000000000000001000000000000000"
            "100000000b0000000200000000000000300200000000000030020000000000004800000000000000"
            "04000000010000000800000000000000180000000000000018000000030000000200000000000000"
            "78020000000000007802000000000000180000000000000000000000000000000100000000000000"
            "00000000000000002000000009000000020000000000000090020000000000009002000000000000"
            "40000000000000000300000000000000080000000000000010000000000000002900000003000000"
            "00000000000000000000000000000000d0020000000000002c000000000000000000000000000000"
            "01000000000000000000000000000000"
        );

        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Default,
                false,
            ),
            r#".globl entrypoint

entrypoint:
  call fn_0068
  ja jmp_0038

jmp_0010:
  lddw r1, 0x1
  call sol_log_64_
  call fn_0068
  exit

jmp_0038:
  lddw r1, 0x3
  call sol_log_64_
  call fn_0088
  ja jmp_0010
  exit

fn_0068:
  lddw r1, 0x2
  call sol_log_64_
  exit

fn_0088:
  lddw r1, 0x4
  call sol_log_64_
  exit
"#
        );

        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Llvm,
                false,
            ),
            r#".globl entrypoint

entrypoint:
  call fn_0068
  goto jmp_0038

jmp_0010:
  r1 = 0x1 ll
  call sol_log_64_
  call fn_0068
  exit

jmp_0038:
  r1 = 0x3 ll
  call sol_log_64_
  call fn_0088
  goto jmp_0010
  exit

fn_0068:
  r1 = 0x2 ll
  call sol_log_64_
  exit

fn_0088:
  r1 = 0x4 ll
  call sol_log_64_
  exit
"#
        );
    }

    #[test]
    fn test_disassemble_with_same_target() {
        // Test program where both call and jump target the same position:
        //
        // .globl entrypoint
        // entrypoint:
        //   call my_func
        //   ja my_func
        //
        // my_func:
        //   lddw r1, 0x1
        //   call sol_log_64_
        //   exit
        let elf_bytes = hex!(
            "7f454c460201010000000000000000000300f70001000000e8000000000000004000000000000000"
            "5802000000000000000000004000380003004000070006000100000005000000e800000000000000"
            "e800000000000000e800000000000000300000000000000030000000000000000010000000000000"
            "0100000004000000b801000000000000b801000000000000b8010000000000007000000000000000"
            "70000000000000000010000000000000020000000600000018010000000000001801000000000000"
            "1801000000000000a000000000000000a00000000000000008000000000000008510000001000000"
            "05000000000000001801000001000000000000000000000085100000ffffffff9500000000000000"
            "1e000000000000000400000000000000110000000000000018020000000000001200000000000000"
            "1000000000000000130000000000000010000000000000000600000000000000b801000000000000"
            "0b000000000000001800000000000000050000000000000000020000000000000a00000000000000"
            "18000000000000001600000000000000000000000000000000000000000000000000000000000000"
            "0000000000000000000000000000000000000000000000000100000010000100e800000000000000"
            "00000000000000000c000000100000000000000000000000000000000000000000656e747279706f"
            "696e7400736f6c5f6c6f675f36345f0008010000000000000a00000002000000002e74657874002e"
            "64796e616d6963002e64796e73796d002e64796e737472002e72656c2e64796e002e730000000000"
            "00000000000000000000000000000000000000000000000000000000000000000000000000000000"
            "00000000000000000000000000000000000000000000000001000000010000000600000000000000"
            "e800000000000000e800000000000000300000000000000000000000000000000400000000000000"
            "00000000000000000700000006000000030000000000000018010000000000001801000000000000"
            "a000000000000000040000000000000008000000000000001000000000000000100000000b000000"
            "0200000000000000b801000000000000b80100000000000048000000000000000400000001000000"
            "08000000000000001800000000000000180000000300000002000000000000000002000000000000"
            "00020000000000001800000000000000000000000000000001000000000000000000000000000000"
            "20000000090000000200000000000000180200000000000018020000000000001000000000000000"
            "03000000000000000800000000000000100000000000000029000000030000000000000000000000"
            "000000000000000028020000000000002c0000000000000000000000000000000100000000000000"
            "0000000000000000"
        );

        // Both fn and jmp labels should be present
        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Default,
                false,
            ),
            r#".globl entrypoint

entrypoint:
  call fn_0010
  ja jmp_0010

fn_0010:
jmp_0010:
  lddw r1, 0x1
  call sol_log_64_
  exit
"#
        );

        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Llvm,
                false,
            ),
            r#".globl entrypoint

entrypoint:
  call fn_0010
  goto jmp_0010

fn_0010:
jmp_0010:
  r1 = 0x1 ll
  call sol_log_64_
  exit
"#
        );
    }

    #[test]
    fn test_disassemble_with_rodata() {
        // Test program with .rodata section
        //
        // .globl entrypoint
        // entrypoint:
        //   lddw r1, my_byte
        //   lddw r2, my_word
        //   lddw r3, my_long
        //   lddw r4, my_quad
        //   call sol_log_64_
        //
        //   lddw r1, my_string
        //   lddw r2, 12
        //   call sol_log_
        //   exit
        //
        // .rodata
        //   my_byte: .byte 0x1, 0x2, 0x3
        //   my_word: .short 0x1234
        //   my_long: .long 0x12345678
        //   my_quad: .quad 0x123456789ABCDEF0
        //   my_string: .ascii "Hello World!"
        let elf_bytes = hex!(
            "7f454c460201010000000000000000000300f70001000000e8000000000000004000000000000000"
            "6003000000000000000000004000380003004000080007000100000005000000e800000000000000"
            "e800000000000000e800000000000000950000000000000095000000000000000010000000000000"
            "0100000004000000300200000000000030020000000000003002000000000000f800000000000000"
            "f8000000000000000010000000000000020000000600000080010000000000008001000000000000"
            "8001000000000000b000000000000000b00000000000000008000000000000001801000060010000"
            "00000000000000001802000063010000000000000000000018030000650100000000000000000000"
            "1804000069010000000000000000000085100000ffffffff18010000710100000000000000000000"
            "180200000c000000000000000000000085100000ffffffff95000000000000000102033412785634"
            "12f0debc9a7856341248656c6c6f20576f726c64210000001e000000000000000400000000000000"
            "1100000000000000b802000000000000120000000000000070000000000000001300000000000000"
            "1000000000000000faffff6f00000000050000000000000006000000000000003002000000000000"
            "0b000000000000001800000000000000050000000000000090020000000000000a00000000000000"
            "28000000000000001600000000000000000000000000000000000000000000000000000000000000"
            "0000000000000000000000000000000000000000000000000100000010000100e800000000000000"
            "00000000000000000c00000010000000000000000000000000000000000000001500000010000000"
            "0000000000000000000000000000000000656e747279706f696e7400736f6c5f6c6f675f00736f6c"
            "5f6c6f675f36345f0000000000000000e8000000000000000800000000000000f800000000000000"
            "08000000000000000801000000000000080000000000000018010000000000000800000000000000"
            "28010000000000000a00000003000000300100000000000008000000000000005001000000000000"
            "0a00000002000000002e74657874002e726f64617461002e64796e616d6963002e64796e73796d00"
            "2e64796e737472002e72656c2e64796e002e73000000000000000000000000000000000000000000"
            "00000000000000000000000000000000000000000000000000000000000000000000000000000000"
            "000000000000000001000000010000000600000000000000e800000000000000e800000000000000"
            "78000000000000000000000000000000040000000000000000000000000000000700000001000000"
            "0200000000000000600100000000000060010000000000001d000000000000000000000000000000"
            "010000000000000000000000000000000f0000000600000003000000000000008001000000000000"
            "8001000000000000b000000000000000050000000000000008000000000000001000000000000000"
            "180000000b0000000200000000000000300200000000000030020000000000006000000000000000"
            "05000000010000000800000000000000180000000000000020000000030000000200000000000000"
            "90020000000000009002000000000000280000000000000000000000000000000100000000000000"
            "000000000000000028000000090000000200000000000000b802000000000000b802000000000000"
            "70000000000000000400000000000000080000000000000010000000000000003100000003000000"
            "00000000000000000000000000000000280300000000000034000000000000000000000000000000"
            "01000000000000000000000000000000"
        );

        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Default,
                false,
            ),
            r#".globl entrypoint

entrypoint:
  lddw r1, data_0000
  lddw r2, data_0003
  lddw r3, data_0005
  lddw r4, data_0009
  call sol_log_64_
  lddw r1, str_0011
  lddw r2, 0xc
  call sol_log_
  exit

.rodata
  data_0000: .byte 0x01, 0x02, 0x03
  data_0003: .word 0x1234
  data_0005: .long 0x12345678
  data_0009: .quad 0x123456789abcdef0
  str_0011: .ascii "Hello World!"
"#
        );

        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Llvm,
                false,
            ),
            r#".globl entrypoint

entrypoint:
  r1 = data_0000 ll
  r2 = data_0003 ll
  r3 = data_0005 ll
  r4 = data_0009 ll
  call sol_log_64_
  r1 = str_0011 ll
  r2 = 0xc ll
  call sol_log_
  exit

.rodata
  data_0000: .byte 0x01, 0x02, 0x03
  data_0003: .word 0x1234
  data_0005: .long 0x12345678
  data_0009: .quad 0x123456789abcdef0
  str_0011: .ascii "Hello World!"
"#
        );
    }

    #[test]
    fn test_disassemble_v3() {
        // Test v3 program with static syscall
        //
        // .globl e
        // e:
        //     lddw r1, 0x1
        //     call sol_log_64_
        //     exit
        let elf_bytes = hex!(
            "7f454c460201010000000000000000000300f7000100000000000000010000004000000000000000"
            "a8000000000000000300000040003800010040000300020001000000010000007800000000000000"
            "00000000010000000000000001000000200000000000000020000000000000000000000000000000"
            "180100000100000000000000000000008500000078312a5c9500000000000000002e74657874002e"
            "73000000000000000000000000000000000000000000000000000000000000000000000000000000"
            "00000000000000000000000000000000000000000000000000000000000000000100000001000000"
            "06000000000000007800000000000000780000000000000020000000000000000000000000000000"
            "04000000000000000000000000000000060000000300000000000000000000000000000000000000"
            "98000000000000000a00000000000000000000000000000001000000000000000000000000000000"
        );

        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Default,
                false,
            ),
            r#".globl entrypoint

entrypoint:
  lddw r1, 0x1
  call sol_log_64_
  exit
"#
        );

        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Llvm,
                false,
            ),
            r#".globl entrypoint

entrypoint:
  r1 = 0x1 ll
  call sol_log_64_
  exit
"#
        );
    }

    #[test]
    fn test_disassemble_call_to_entrypoint() {
        // Test v3 program that calls its own entrypoint
        //
        // .globl entrypoint
        // entrypoint:
        //     call helper
        //     exit
        //
        // helper:
        //     call entrypoint
        //     exit
        let elf_bytes = hex!(
            "7f454c460201010000000000000000000300f7000100000000000000010000004000000000000000"
            "00000000000000000300000040003800010040000000000001000000010000007800000000000000"
            "00000000010000000000000001000000200000000000000020000000000000000000000000000000"
            "8510000001000000950000000000000085100000fdffffff9500000000000000"
        );

        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Default,
                false,
            ),
            r#".globl entrypoint

entrypoint:
  call fn_0010
  exit

fn_0010:
  call entrypoint
  exit
"#
        );
    }

    #[test]
    fn test_disassemble_v0_lddw_function_address() {
        // v0 code addresses in lddw are turned into instruction indexes, so
        // they need a label or the output loads the index instead.
        let source = r#".globl entrypoint
entrypoint:
  lddw r1, func
  callx r1
  exit
func:
  mov64 r0, 0
  exit
"#;
        let assembler = sbpf_assembler::Assembler::new(
            sbpf_assembler::AssemblerOption::default().with_arch(sbpf_assembler::SbpfArch::V0),
        );
        let elf_bytes = assembler.assemble(source).unwrap();

        let asm = disassemble_program(
            Program::from_bytes(&elf_bytes).unwrap(),
            AsmFormat::Default,
            false,
        );
        let expected = r#".globl entrypoint
entrypoint:
  lddw r1, fn_0020
  callx r1
  exit
fn_0020:
  mov64 r0, 0x0
  exit
"#;
        assert_eq!(ast(&asm), ast(expected));
        assert_eq!(assembler.assemble(&asm).unwrap(), elf_bytes);
    }

    #[test]
    fn test_disassemble_v0_lddw_number_in_text_range() {
        // .text runs from 0xe8 to 0x108 here, but 256 has no relocation, so it
        // stays a number.
        let source = r#".globl entrypoint
entrypoint:
  lddw r1, 256
  call sol_log_64_
  exit
"#;
        let assembler = sbpf_assembler::Assembler::new(
            sbpf_assembler::AssemblerOption::default().with_arch(sbpf_assembler::SbpfArch::V0),
        );
        let elf_bytes = assembler.assemble(source).unwrap();

        let asm = disassemble_program(
            Program::from_bytes(&elf_bytes).unwrap(),
            AsmFormat::Default,
            false,
        );
        assert!(asm.contains("lddw r1, 0x100"), "{asm}");
        assert_eq!(assembler.assemble(&asm).unwrap(), elf_bytes);
    }

    /// Parses a v0 program and clears the spans, so two programs that only
    /// differ in layout compare equal.
    fn ast(program: &str) -> Vec<sbpf_assembler::astnode::ASTNode> {
        use sbpf_assembler::{astnode::ASTNode, parser::Token};

        fn strip(token: &mut Token) {
            match token {
                Token::Directive(_, span)
                | Token::Identifier(_, span)
                | Token::ImmediateValue(_, span)
                | Token::StringLiteral(_, span)
                | Token::VectorLiteral(_, span) => *span = 0..0,
            }
        }

        let layout = sbpf_assembler::parser::parse(program, sbpf_assembler::SbpfArch::V0)
            .unwrap_or_else(|errors| panic!("parse failed: {errors:?}"));
        let mut nodes = layout.code_section.get_nodes().clone();
        nodes.extend(layout.data_section.get_nodes().iter().cloned());
        for node in &mut nodes {
            match node {
                ASTNode::Directive { directive } => {
                    directive.span = 0..0;
                    directive.args.iter_mut().for_each(strip);
                }
                ASTNode::GlobalDecl { global_decl } => global_decl.span = 0..0,
                ASTNode::EquDecl { equ_decl } => {
                    equ_decl.span = 0..0;
                    strip(&mut equ_decl.value);
                }
                ASTNode::ExternDecl { extern_decl } => {
                    extern_decl.span = 0..0;
                    extern_decl.args.iter_mut().for_each(strip);
                }
                ASTNode::RodataDecl { rodata_decl } => rodata_decl.span = 0..0,
                ASTNode::Label { label, .. } => label.span = 0..0,
                ASTNode::ROData { rodata, .. } => {
                    rodata.span = 0..0;
                    rodata.args.iter_mut().for_each(strip);
                }
                ASTNode::Instruction { instruction, .. } => instruction.span = 0..0,
            }
        }
        nodes
    }

    #[test]
    fn test_disassemble_v3_with_rodata() {
        // Test v3 program with rodata
        //
        // .globl e
        // e:
        //   lddw r1, msg
        //   lddw r2, 5
        //   call sol_log_
        //   exit
        //
        // .rodata
        //   msg: .ascii "hello"
        let elf_bytes = hex!(
            "7f454c460201010000000000000000000300f7000100000000000000010000004000000000000000"
            "0001000000000000030000004000380002004000040003000100000004000000b000000000000000"
            "00000000000000000000000000000000080000000000000008000000000000000000000000000000"
            "0100000001000000b800000000000000000000000100000000000000010000003000000000000000"
            "3000000000000000000000000000000068656c6c6f00000018010000000000000000000000000000"
            "1802000005000000000000000000000085000000bd5975209500000000000000002e74657874002e"
            "726f64617461002e7300000000000000000000000000000000000000000000000000000000000000"
            "00000000000000000000000000000000000000000000000000000000000000000000000000000000"
            "07000000010000000200000000000000b000000000000000b0000000000000000500000000000000"
            "00000000000000000100000000000000000000000000000001000000010000000600000000000000"
            "b800000000000000b800000000000000300000000000000000000000000000000400000000000000"
            "00000000000000000e0000000300000000000000000000000000000000000000e800000000000000"
            "1200000000000000000000000000000001000000000000000000000000000000"
        );

        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Default,
                false,
            ),
            r#".globl entrypoint

entrypoint:
  lddw r1, str_0000
  lddw r2, 0x5
  call sol_log_
  exit

.rodata
  str_0000: .ascii "hello"
"#
        );

        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Llvm,
                false,
            ),
            r#".globl entrypoint

entrypoint:
  r1 = str_0000 ll
  r2 = 0x5 ll
  call sol_log_
  exit

.rodata
  str_0000: .ascii "hello"
"#
        );
    }

    #[test]
    fn test_disassemble_v0_with_rodata_relocations() {
        // Test v0 program with rodata relocation
        // .globl e
        // e:
        //   exit
        //
        // fn_0008:
        //   exit
        //
        // .rodata
        //   data_0000: .quad 0x1111111111111111
        //   data_0008: .quad data_0000
        //   data_0010: .quad fn_0008
        let elf_bytes = hex!(
            "7f454c460201010000000000000000000300f70001000000e80000000000000040000000000000005802000000000000"
            "000000004000380003004000080007000100000005000000e800000000000000e800000000000000e800000000000000"
            "2800000000000000280000000000000000100000000000000100000004000000c001000000000000c001000000000000"
            "c00100000000000060000000000000006000000000000000001000000000000002000000060000001001000000000000"
            "10010000000000001001000000000000b000000000000000b00000000000000008000000000000009500000000000000"
            "9500000000000000111111111111111100000000f800000000000000f00000001e000000000000000400000000000000"
            "110000000000000000020000000000001200000000000000200000000000000013000000000000001000000000000000"
            "faffff6f0000000002000000000000000600000000000000c0010000000000000b000000000000001800000000000000"
            "0500000000000000f0010000000000000a00000000000000100000000000000016000000000000000000000000000000"
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000100000010000100"
            "e800000000000000000000000000000000656e747279706f696e74000000000000010000000000000800000000000000"
            "08010000000000000800000000000000002e74657874002e726f64617461002e64796e616d6963002e64796e73796d00"
            "2e64796e737472002e72656c2e64796e002e730000000000000000000000000000000000000000000000000000000000"
            "000000000000000000000000000000000000000000000000000000000000000000000000000000000100000001000000"
            "0600000000000000e800000000000000e800000000000000100000000000000000000000000000000400000000000000"
            "000000000000000007000000010000000200000000000000f800000000000000f8000000000000001800000000000000"
            "0000000000000000010000000000000000000000000000000f0000000600000003000000000000001001000000000000"
            "1001000000000000b000000000000000050000000000000008000000000000001000000000000000180000000b000000"
            "0200000000000000c001000000000000c001000000000000300000000000000005000000010000000800000000000000"
            "180000000000000020000000030000000200000000000000f001000000000000f0010000000000001000000000000000"
            "000000000000000001000000000000000000000000000000280000000900000002000000000000000002000000000000"
            "000200000000000020000000000000000400000000000000080000000000000010000000000000003100000003000000"
            "000000000000000000000000000000002002000000000000340000000000000000000000000000000100000000000000"
            "0000000000000000"
        );

        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Default,
                false,
            ),
            r#".globl entrypoint

entrypoint:
  exit

fn_0008:
  exit

.rodata
  data_0000: .quad 0x1111111111111111
  data_0008: .quad data_0000
  data_0010: .quad fn_0008
"#
        );
    }

    #[test]
    fn test_disassemble_raw() {
        let elf_bytes = hex!(
            "7f454c460201010000000000000000000300f70001000000e8000000000000004000000000000000"
            "0003000000000000000000004000380003004000070006000100000005000000e800000000000000"
            "e800000000000000e800000000000000a800000000000000a8000000000000000010000000000000"
            "0100000004000000300200000000000030020000000000003002000000000000a000000000000000"
            "a0000000000000000010000000000000020000000600000090010000000000009001000000000000"
            "9001000000000000a000000000000000a0000000000000000800000000000000851000000c000000"
            "05000500000000001801000001000000000000000000000085100000ffffffff8510000007000000"
            "95000000000000001801000003000000000000000000000085100000ffffffff8510000006000000"
            "0500f6ff0000000095000000000000001801000002000000000000000000000085100000ffffffff"
            "95000000000000001801000004000000000000000000000085100000ffffffff9500000000000000"
            "1e000000000000000400000000000000110000000000000090020000000000001200000000000000"
            "40000000000000001300000000000000100000000000000006000000000000003002000000000000"
            "0b000000000000001800000000000000050000000000000078020000000000000a00000000000000"
            "18000000000000001600000000000000000000000000000000000000000000000000000000000000"
            "0000000000000000000000000000000000000000000000000100000010000100e800000000000000"
            "00000000000000000c000000100000000000000000000000000000000000000000656e747279706f"
            "696e7400736f6c5f6c6f675f36345f0008010000000000000a000000020000003001000000000000"
            "0a0000000200000060010000000000000a0000000200000080010000000000000a00000002000000"
            "002e74657874002e64796e616d6963002e64796e73796d002e64796e737472002e72656c2e64796e"
            "002e7300000000000000000000000000000000000000000000000000000000000000000000000000"
            "00000000000000000000000000000000000000000000000000000000000000000100000001000000"
            "0600000000000000e800000000000000e800000000000000a8000000000000000000000000000000"
            "04000000000000000000000000000000070000000600000003000000000000009001000000000000"
            "9001000000000000a000000000000000040000000000000008000000000000001000000000000000"
            "100000000b0000000200000000000000300200000000000030020000000000004800000000000000"
            "04000000010000000800000000000000180000000000000018000000030000000200000000000000"
            "78020000000000007802000000000000180000000000000000000000000000000100000000000000"
            "00000000000000002000000009000000020000000000000090020000000000009002000000000000"
            "40000000000000000300000000000000080000000000000010000000000000002900000003000000"
            "00000000000000000000000000000000d0020000000000002c000000000000000000000000000000"
            "01000000000000000000000000000000"
        );

        // Disassembled program should have no labels.
        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Default,
                true,
            ),
            r#"call 0xc
ja +0x5
lddw r1, 0x1
call sol_log_64_
call 0x7
exit
lddw r1, 0x3
call sol_log_64_
call 0x6
ja -0xa
exit
lddw r1, 0x2
call sol_log_64_
exit
lddw r1, 0x4
call sol_log_64_
exit
"#
        );

        // Disassembled program should have no labels.
        assert_eq!(
            disassemble_program(
                Program::from_bytes(&elf_bytes).unwrap(),
                AsmFormat::Llvm,
                true,
            ),
            r#"call 0xc
goto +0x5
r1 = 0x1 ll
call sol_log_64_
call 0x7
exit
r1 = 0x3 ll
call sol_log_64_
call 0x6
goto -0xa
exit
r1 = 0x2 ll
call sol_log_64_
exit
r1 = 0x4 ll
call sol_log_64_
exit
"#
        );
    }
}
