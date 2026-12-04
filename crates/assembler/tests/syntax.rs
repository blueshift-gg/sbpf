use {
    sbpf_assembler::{Assembler, AssemblerOption},
    std::{env, fs, path::PathBuf},
};

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn assemble(filename: &str) -> Vec<u8> {
    let source = fs::read_to_string(fixtures_dir().join(filename))
        .unwrap_or_else(|e| panic!("failed to read {}: {}", filename, e));
    let assembler = Assembler::new(AssemblerOption::default());
    assembler
        .assemble(&source)
        .unwrap_or_else(|e| panic!("failed to assemble {}: {:?}", filename, e))
}

#[test]
fn test_default_and_llvm_produce_same_bytecode() {
    // opcodes.s and opcodes_llvm.s are both the same test program,
    // written in default sBPF assembly and the LLVM dialect
    // respectively. Hence,they should produce identical bytecode.
    let default_bytecode = assemble("opcodes.s");
    let llvm_bytecode = assemble("opcodes_llvm.s");
    assert_eq!(
        default_bytecode, llvm_bytecode,
        "should produce identical bytecode"
    );
}

#[test]
fn test_mixed_syntax_error() {
    // Test program that mixes default sBPF assembly and the LLVM dialect.
    let source = r#"
.globl entrypoint
entrypoint:
    add64 r1, r2
    r2 += r3
    exit
    "#;
    let assembler = Assembler::new(AssemblerOption::default());
    let err = assembler.assemble(source).unwrap_err();
    assert!(
        err.iter().any(|e| e.to_string().contains("Parse error")),
        "mixed syntax should produce a parse error"
    );
}

fn wrap_program(line: &str) -> String {
    format!(".globl e\ne:\n    {line}\n    exit\n")
}

fn wrap_rodata(line: &str) -> String {
    format!(".globl e\ne:\n    exit\n.rodata\n{line}\n")
}

fn expect_parse_error(assembler: &Assembler, source: &str) {
    match assembler.assemble(source) {
        Ok(_) => panic!("{source}: expected a parse error, but assembled successfully"),
        Err(errors) => assert!(
            errors.iter().any(|e| e.to_string().contains("Parse error")),
            "{source}: expected a parse error, got: {errors:?}"
        ),
    }
}

#[test]
fn test_invalid_space_gives_parse_error() {
    let assembler = Assembler::new(AssemblerOption::default());
    let invalid = [
        "mov64r1, 0x1",
        "add64r1, r2",
        "mov32r1, 0x1",
        "or32r1, r2",
        "neg32r1",
        "neg64r1",
        "lddwr1, 0x1",
        "ldxbr1, [r2+0]",
        "ldxdwr1, [r2+0]",
        "jeqr1, 0x1, +5",
        "jeq32r1, 0x1, +5",
        "ja5",
        "be16r1",
        "callxr1",
        "call_test",
        "callsol_log_",
        // LLVM dialect
        "ifr1 == r2 goto 5",
        "ifw1 == w2 goto 5",
        "if r1 == r2 goto5",
        "if r1 == r2goto 5",
        "if w1 == w2goto 5",
        "if r1 == 5goto 5",
        "if r1 == 0x1goto 5",
        "r1 = 0x1ll",
        "goto5",
        "goto_target",
        "if r1 == r2 goto_target",
    ];
    for line in invalid {
        expect_parse_error(&assembler, &wrap_program(line));
    }
}

#[test]
fn test_no_space_after_directive_gives_parse_error() {
    let assembler = Assembler::new(AssemblerOption::default());
    let invalid = [
        ".globle\ne:\n    exit\n".to_string(),
        ".externsymbol\n.globl e\ne:\n    exit\n".to_string(),
        ".equSIZE, 1\n.globl e\ne:\n    exit\n".to_string(),
        ".equ_SIZE, 1\n.globl e\ne:\n    exit\n".to_string(),
        wrap_rodata("data: .ascii\"hi\""),
        wrap_rodata("data: .byte1"),
        wrap_rodata("data:.short1"),
        wrap_rodata("data:.half1"),
        wrap_rodata("data: .word1"),
        wrap_rodata("data: .int1"),
        wrap_rodata("data: .long1"),
        wrap_rodata("data: .quadtest"),
    ];
    for line in invalid {
        expect_parse_error(&assembler, &line);
    }
}

#[test]
fn test_valid_space_gives_no_parse_error() {
    let assembler = Assembler::new(AssemblerOption::default());
    let valid = [
        "mov64 r1, 0x1",
        "mov64 r1,0x1",
        "mov64 r1,       0x1",
        "ja+1",
        "stxb [r1+0],     r2",
        "stxb[r1+0], r2",
        "jeq r1,0x1,+5",
        "jeq32 r1, 0x1, +5",
        "ja +1",
        "ja+1",
        // LLVM dialect
        "r1 += r2",
        "r1+=r2",
        "r1 = 0x1       ll",
        "if r1 == r2 goto 5",
        "if r1==r2 goto 5",
        "if r1 == r2 goto+5",
        "if r1 == r2 goto +5",
        "goto +1",
        "goto+1",
    ];
    for line in valid {
        if let Err(errors) = assembler.assemble(&wrap_program(line)) {
            panic!("{line}: should assemble, got: {errors:?}");
        }
    }
}
