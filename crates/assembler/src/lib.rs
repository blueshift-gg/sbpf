use {anyhow::Result, codespan::Files};

// Parser
pub mod parser;

// Preprocessor (include + macro expansion)
pub mod preprocessor;

// Error handling and diagnostics
pub mod errors;
pub mod macros;

// Intermediate Representation
pub mod ast;
pub mod astnode;
pub mod dynsym;
pub mod optimizer;

// ELF header, program, section
pub mod header;
pub mod program;
pub mod section;

// Debug info
pub mod debug;

// WASM bindings
#[cfg(target_arch = "wasm32")]
pub mod wasm;

pub use self::{
    ast::OptimizationConfig,
    astnode::ASTNode,
    debug::DebugData,
    errors::CompileError,
    parser::{ProgramLayout, Token, parse, parse_with_optimization},
    preprocessor::{
        FileResolver, FsFileResolver, MockFileResolver, PreprocessResult, preprocess,
        source_map::{FileRegistry, SourceMap, SourceOrigin},
    },
    program::Program,
};

/// sBPF target architecture
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SbpfArch {
    V0,
    #[default]
    V3,
}

impl SbpfArch {
    pub fn is_v3(&self) -> bool {
        matches!(self, SbpfArch::V3)
    }

    pub fn e_flags(&self) -> u32 {
        match self {
            SbpfArch::V0 => 0,
            SbpfArch::V3 => 3,
        }
    }
}

/// Debug mode configuration for the assembler
#[derive(Debug, Clone)]
pub struct DebugMode {
    /// Source filename for debug info
    pub filename: String,
    /// Source directory for debug info
    pub directory: String,
}

/// Options for the assembler
#[derive(Debug, Clone, Default)]
pub struct AssemblerOption {
    /// sBPF target architecture
    pub arch: SbpfArch,
    /// Optional debug mode configuration
    pub debug_mode: Option<DebugMode>,
    /// Optional optimization and CFG diagnostic configuration
    pub optimization: OptimizationConfig,
}

impl AssemblerOption {
    /// Set the target architecture
    pub fn with_arch(mut self, arch: SbpfArch) -> Self {
        self.arch = arch;
        self
    }

    /// Enable debug mode with the given config
    pub fn with_debug_mode(mut self, debug_mode: DebugMode) -> Self {
        self.debug_mode = Some(debug_mode);
        self
    }
}

/// An error enriched with source location information from preprocessing.
/// Wraps a `CompileError` with the resolved original source location.
#[derive(Debug)]
pub struct AssemblerError {
    pub error: CompileError,
    pub origin: Option<SourceOrigin>,
    /// Column offset (0-based) within the original line, if known.
    pub column: Option<usize>,
}

impl std::fmt::Display for AssemblerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.error)
    }
}

impl std::error::Error for AssemblerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Returned when assembly with preprocessing fails.
/// Contains the errors and the file registry so callers can render
/// diagnostics against the original source files.
#[derive(Debug)]
pub struct AssembleErrors {
    pub errors: Vec<AssemblerError>,
    pub file_registry: FileRegistry,
}

/// Assembler for SBPF assembly code
#[derive(Debug, Clone)]
pub struct Assembler {
    options: AssemblerOption,
}

impl Assembler {
    /// Create a new Assembler with the given options
    pub fn new(options: AssemblerOption) -> Self {
        Self { options }
    }

    /// Assemble source code directly (no preprocessing).
    /// This is the original API -- macros and includes are not supported.
    pub fn assemble(&self, source: &str) -> Result<Vec<u8>, Vec<CompileError>> {
        let parse_result = match parse_with_optimization(
            source,
            self.options.arch,
            self.options.optimization.clone(),
        ) {
            Ok(result) => result,
            Err(errors) => {
                return Err(errors);
            }
        };

        // Build debug data if debug mode is enabled
        let debug_data = if let Some(ref debug_mode) = self.options.debug_mode {
            let (lines, labels) = collect_line_and_label_entries(source, &parse_result);
            let code_end = parse_result.code_section.get_size();

            Some(DebugData {
                filename: debug_mode.filename.clone(),
                directory: debug_mode.directory.clone(),
                lines,
                labels,
                code_start: 0,
                code_end,
            })
        } else {
            None
        };

        let program = Program::from_parse_result(parse_result, debug_data);
        let bytecode = program.emit_bytecode();
        Ok(bytecode)
    }

    /// Assemble with preprocessing: resolves `.include` and expands `.macro` directives
    /// before parsing. Errors include source location information from the source map,
    /// and the file registry is returned so callers can render diagnostics against
    /// original source files.
    pub fn assemble_with_preprocess(
        &self,
        source: &str,
        source_path: &str,
        resolver: Option<&dyn FileResolver>,
    ) -> Result<Vec<u8>, AssembleErrors> {
        // Run preprocessor
        let preprocess_result =
            preprocess(source, source_path, resolver).map_err(|failure| AssembleErrors {
                errors: failure
                    .errors
                    .into_iter()
                    .map(|e| AssemblerError {
                        error: e.error,
                        origin: e.origin,
                        column: None,
                    })
                    .collect(),
                file_registry: failure.file_registry,
            })?;

        let expanded = &preprocess_result.expanded_source;
        let source_map = &preprocess_result.source_map;

        // Parse the expanded source
        let parse_result = match parse_with_optimization(
            expanded,
            self.options.arch,
            self.options.optimization.clone(),
        ) {
            Ok(result) => result,
            Err(errors) => {
                // Extract file registry from source map before moving errors
                let file_registry = source_map.file_registry.clone();
                return Err(AssembleErrors {
                    errors: errors
                        .into_iter()
                        .map(|e| {
                            let span = e.span();
                            let origin = source_map.resolve_span(span, expanded).clone();
                            // Compute column offset within the line from the
                            // expanded source so we can highlight the right token.
                            let col = expanded[..span.start]
                                .rfind('\n')
                                .map(|nl| span.start - nl - 1)
                                .unwrap_or(span.start);
                            AssemblerError {
                                error: e,
                                column: Some(col),
                                origin: Some(origin),
                            }
                        })
                        .collect(),
                    file_registry,
                });
            }
        };

        // Build debug data if debug mode is enabled
        let debug_data = if let Some(ref debug_mode) = self.options.debug_mode {
            let (lines, labels) = collect_line_and_label_entries(expanded, &parse_result);
            let code_end = parse_result.code_section.get_size();

            Some(DebugData {
                filename: debug_mode.filename.clone(),
                directory: debug_mode.directory.clone(),
                lines,
                labels,
                code_start: 0,
                code_end,
            })
        } else {
            None
        };

        let program = Program::from_parse_result(parse_result, debug_data);
        let bytecode = program.emit_bytecode();
        Ok(bytecode)
    }

    /// Convenience method: read a file from disk and assemble with full preprocessing.
    pub fn assemble_file(&self, path: &std::path::Path) -> Result<Vec<u8>, AssembleErrors> {
        let source = std::fs::read_to_string(path).map_err(|e| AssembleErrors {
            errors: vec![AssemblerError {
                error: CompileError::IncludeReadError {
                    path: path.display().to_string(),
                    reason: e.to_string(),
                    span: 0..0,
                    custom_label: Some("Failed to read source file".to_string()),
                },
                origin: None,
                column: None,
            }],
            file_registry: FileRegistry::new(),
        })?;

        let source_path = path.to_string_lossy();
        let resolver = FsFileResolver::new();
        self.assemble_with_preprocess(&source, &source_path, Some(&resolver))
    }
}

type LineEntry = (u64, u32); // (offset, line)
type LabelEntry = (String, u64, u32); // (label, offset, line)

/// Helper function to collect line and label entries
fn collect_line_and_label_entries(
    source: &str,
    parse_result: &ProgramLayout,
) -> (Vec<LineEntry>, Vec<LabelEntry>) {
    let mut files: Files<&str> = Files::new();
    let file_id = files.add("source", source);

    let mut line_entries = Vec::new();
    let mut label_entries = Vec::new();

    for node in parse_result.code_section.get_nodes() {
        match node {
            ASTNode::Instruction {
                instruction,
                offset,
                ..
            } => {
                let line_index = files.line_index(file_id, instruction.span.start as u32);
                let line_number = (line_index.to_usize() + 1) as u32;
                line_entries.push((*offset, line_number));
            }
            ASTNode::Label { label, offset } => {
                let line_index = files.line_index(file_id, label.span.start as u32);
                let line_number = (line_index.to_usize() + 1) as u32;
                label_entries.push((label.name.clone(), *offset, line_number));
            }
            _ => {}
        }
    }

    for node in parse_result.data_section.get_nodes() {
        let (name, span, offset) = match node {
            ASTNode::ROData { rodata, offset } => (&rodata.name, &rodata.span, offset),
            ASTNode::Label { label, offset } => (&label.name, &label.span, offset),
            _ => continue,
        };
        let line_index = files.line_index(file_id, span.start as u32);
        let line_number = (line_index.to_usize() + 1) as u32;
        label_entries.push((name.clone(), *offset, line_number));
    }

    (line_entries, label_entries)
}

#[cfg(test)]
pub fn assemble(source: &str) -> Result<Vec<u8>, Vec<CompileError>> {
    let options = AssemblerOption::default();
    let assembler = Assembler::new(options);
    assembler.assemble(source)
}

#[cfg(test)]
pub fn assemble_with_debug_data(
    source: &str,
    filename: &str,
    directory: &str,
) -> Result<Vec<u8>, Vec<CompileError>> {
    let options = AssemblerOption::default().with_debug_mode(DebugMode {
        filename: filename.to_string(),
        directory: directory.to_string(),
    });
    let assembler = Assembler::new(options);
    assembler.assemble(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_assemble_success() {
        let source = "exit";
        let result = assemble(source);
        assert!(result.is_ok());
        let bytecode = result.unwrap();
        assert!(!bytecode.is_empty());
    }

    #[test]
    fn test_assemble_parse_error() {
        let source = "invalid_xyz";
        let result = assemble(source);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_error_has_correct_span() {
        // Verify parse errors point to the actual error position,
        // not span 0..len (which would lose position info for source maps).
        let source = ".rodata\n    thing2: .bogus 5\n.text\nentrypoint:\n    exit\n";
        let result = assemble(source);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        let span = errors[0].span();
        // The error should point somewhere near ".bogus" (byte ~20), NOT 0..len
        assert!(
            span.start > 0,
            "Error span should not start at 0, got {:?}",
            span
        );
        assert!(
            span.end < source.len(),
            "Error span should not cover entire source, got {:?}",
            span
        );
        // Verify the span actually points at ".bogus", not at "thing2"
        let error_text = &source[span.start..span.end.min(source.len())];
        assert!(
            error_text.starts_with('.'),
            "Error should point at '.bogus', but points at: '{}'",
            &source[span.start..span.start + 10.min(source.len() - span.start)]
        );
    }

    #[test]
    fn test_assemble_with_equ_directive() {
        let source = r#"
        .globl entrypoint
        .equ MY_CONST, 42
        entrypoint:
            mov64 r1, MY_CONST
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_ok());
    }

    #[test]
    fn test_assemble_const_expr_overflow_errors() {
        for expr in ["BIG + 1", "BIG * 2"] {
            let source = format!(
                r#"
                .globl entrypoint
                .equ BIG, 0x7FFFFFFFFFFFFFFF
                entrypoint:
                    lddw r1, {expr}
                    exit
                "#
            );
            let result = assemble(&source);
            assert!(result.is_err(), "expected error for '{expr}'");
            assert!(matches!(
                result.unwrap_err().first(),
                Some(CompileError::ArithmeticError { .. })
            ));
        }
    }

    #[test]
    fn test_assemble_const_expr_div_by_zero_errors() {
        let source = r#"
        .globl entrypoint
        entrypoint:
            lddw r1, 8 / 0
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(matches!(
            errors.first(),
            Some(CompileError::ArithmeticError { .. })
        ));
        // The diagnostic must point at the offending expression, not 0..len.
        assert!(errors[0].span().start > 0);
    }

    #[test]
    fn test_assemble_const_expr_overflow_in_directive_errors() {
        // The directive-value evaluator must also be overflow-safe.
        let source = r#"
        .globl entrypoint
        .equ BAD, 0x7FFFFFFFFFFFFFFF + 1
        entrypoint:
            lddw r1, BAD
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err().first(),
            Some(CompileError::ArithmeticError { .. })
        ));
    }

    #[test]
    fn test_assemble_valid_const_expr_still_folds() {
        // Regression: in-range arithmetic must keep folding correctly.
        let source = r#"
        .globl entrypoint
        .equ A, 0x10
        .equ B, 0x20
        entrypoint:
            lddw r1, A * 4 + B
            exit
        "#;
        assert!(assemble(source).is_ok());
    }

    #[test]
    fn test_assemble_const_expr_precedence() {
        // `*` and `/` bind tighter than `+` and `-`, and equal precedence folds
        // left to right, both in `.equ` and in operands.
        let program = |expr: &str| {
            let source = format!(
                r#"
        .globl entrypoint
        .equ C, {expr}
        entrypoint:
            mov64 r1, C
            mov64 r2, {expr}
            exit
        "#
            );
            assemble(&source).unwrap()
        };
        for (expr, value) in [
            ("10 - 3 - 2", "5"),
            ("100 / 10 / 5", "2"),
            ("2 * 3 + 4", "10"),
            ("2 + 3 * 4", "14"),
            ("20 - 6 / 2", "17"),
            ("(2 + 3) * 4", "20"),
        ] {
            assert_eq!(
                program(expr),
                program(value),
                "{expr} should fold to {value}"
            );
        }
    }

    #[test]
    fn test_assemble_duplicate_label_error() {
        let source = r#"
        .globl entrypoint
        entrypoint:
            mov64 r1, 1
        entrypoint:
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(!errors.is_empty());
    }

    #[test]
    fn test_optimizer_jump_label_skips_rodata_names() {
        let build = |rodata_name: &str| {
            let source = format!(
                r#"
                .globl entrypoint
                entrypoint:
                    ja +1
                    mov64 r0, 1
                    mov64 r0, 2
                    exit
                .rodata
                {rodata_name}: .byte 7
                "#
            );
            let options = AssemblerOption {
                optimization: OptimizationConfig::enabled(),
                ..Default::default()
            };
            Assembler::new(options).assemble(&source).unwrap()
        };
        // The optimizer names the jump target at offset 16 `temp_16`.
        assert_eq!(build("temp_16"), build("other"));

        // A bare rodata label occupies the name just the same.
        let build_bare = |rodata_name: &str| {
            let source = format!(
                ".globl entrypoint\nentrypoint:\n    ja +1\n    mov64 r0, 1\n    mov64 r0, 2\n    \
                 exit\n.rodata\n{rodata_name}:\n"
            );
            let options = AssemblerOption {
                optimization: OptimizationConfig::enabled(),
                ..Default::default()
            };
            Assembler::new(options).assemble(&source).unwrap()
        };
        assert_eq!(build_bare("temp_16"), build_bare("other"));
    }

    #[test]
    fn test_assemble_undefined_label_error() {
        let instructions = [
            "mov64 r1, UNDEF",
            "jeq r1, UNDEF, done",
            "jeq32 r1, UNDEF, done",
            "stb [r1+0], UNDEF",
            "stb [r1+UNDEF], 0x1",
            "stxb [r1+UNDEF], r2",
            "ldxb r1, [r2+UNDEF]",
            "call UNDEF",
            "lddw r1, UNDEF",
            "ja UNDEF",
            "jeq r1, 0x1, UNDEF",
            "jeq r1, r2, UNDEF",
            "jeq32 r1, 0x1, UNDEF",
            "jeq32 r1, r2, UNDEF",
        ];

        for instruction in instructions {
            let source = format!(
                r#"
                .globl e
                e:
                    {instruction}
                    exit
                done:
                    exit
                "#
            );
            let instruction_start = source.find(instruction).unwrap();
            let instruction_end = instruction_start + instruction.len();
            let errors = assemble(&source).unwrap_err();

            assert_eq!(errors.len(), 1, "unexpected errors for `{instruction}`");
            match &errors[0] {
                CompileError::UndefinedLabel { label, span, .. } => {
                    assert_eq!(label, "UNDEF", "unexpected label for `{instruction}`");
                    assert_eq!(
                        span,
                        &(instruction_start..instruction_end),
                        "unexpected span for `{instruction}`"
                    );
                }
                error => {
                    panic!("unexpected error for `{instruction}`: {error:?}")
                }
            }
        }
    }

    #[test]
    fn test_assemble_undefined_entry_point() {
        let directive = ".globl intened";
        let source = format!("{directive}\nintended:\n    exit\n");
        let errors = assemble(&source).unwrap_err();
        assert!(
            matches!(
                errors.as_slice(),
                [CompileError::UndefinedLabel { label, span, .. }]
                    if label == "intened" && span == &(0..directive.len())
            ),
            "unexpected errors: {errors:?}"
        );
    }

    #[test]
    fn test_assemble_extern_directive() {
        let source = r#"
        .globl entrypoint
        .extern my_extern_symbol
        entrypoint:
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_ok());
    }

    #[test]
    fn test_assemble_rodata_section() {
        let source = r#"
        .globl entrypoint
        .rodata
        my_data: .ascii "hello"
        .text
        entrypoint:
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_ok());
    }

    #[test]
    fn test_assemble_multiline_ascii_with_comment_marker() {
        let source = r#"
.globl entrypoint
entrypoint:
    lddw r1, message
    exit
.rodata
message: .ascii "AB
#CD
E"
"#;
        let assembler = Assembler::new(AssemblerOption::default());
        let result = assembler.assemble_with_preprocess(source, "test.s", None);
        let expected = assemble(
            r#"
.globl entrypoint
entrypoint:
    lddw r1, message
    exit
.rodata
message: .byte 0x41, 0x42, 0x0a, 0x23, 0x43, 0x44, 0x0a, 0x45
"#,
        );
        assert_eq!(result.unwrap(), expected.unwrap());
    }

    #[test]
    fn test_assemble_rodata_byte() {
        let source = r#"
        .globl entrypoint
        .rodata
        my_byte: .byte 0x42
        .text
        entrypoint:
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_ok());
    }

    #[test]
    fn test_assemble_rodata_multiple_bytes() {
        let source = r#"
        .globl entrypoint
        .rodata
        my_bytes: .byte 0x01, 0x02, 0x03, 0x04
        .text
        entrypoint:
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_ok());
    }

    #[test]
    fn test_assemble_rodata_mixed() {
        let source = r#"
        .globl entrypoint
        .rodata
        data1: .byte 0x42
        data2: .ascii "test"
        .text
        entrypoint:
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_ok());
    }

    #[test]
    fn test_assemble_rodata_out_of_range_errors() {
        for data in [
            "data: .byte 256",
            "data: .byte -129",
            "data: .short 0x10000",
            "data: .int 0x100000000",
            "data:\n.byte 0x1ff",
        ] {
            let source = format!(".globl entrypoint\nentrypoint:\n    exit\n.rodata\n{data}\n");
            let result = assemble(&source);
            assert!(
                matches!(
                    result.as_ref().map_err(|e| e.first()),
                    Err(Some(CompileError::OutOfRangeLiteral { .. }))
                ),
                "expected out of range error for '{data}', got {:?}",
                result.err()
            );
        }
    }

    #[test]
    fn test_assemble_jump_out_of_range_errors() {
        let forward = |filler: usize| {
            format!(
                "entrypoint:\n    ja target\n{}target:\n    exit\n",
                "    mov64 r0, 0\n".repeat(filler)
            )
        };
        let backward = |filler: usize| {
            format!(
                "entrypoint:\ntarget:\n{}    ja target\n    exit\n",
                "    mov64 r0, 0\n".repeat(filler)
            )
        };

        assert!(assemble(&forward(32767)).is_ok());
        assert!(assemble(&backward(32767)).is_ok());

        for source in [forward(32768), backward(32768)] {
            let errors = assemble(&source).unwrap_err();
            assert_eq!(errors.len(), 1, "unexpected errors: {errors:?}");
            assert!(
                matches!(
                    &errors[0],
                    CompileError::BytecodeError { custom_label, .. }
                        if custom_label.as_deref() == Some("Branch target out of range")
                ),
                "unexpected error: {:?}",
                errors[0]
            );
        }
    }

    #[test]
    fn test_assemble_immediate_out_of_range_errors() {
        // `imm` holds 32 bits and wider values used to lose their high half, so
        // `mov64 r1, 0x100000001` assembled as `mov64 r1, 0x1`. Values above
        // i32::MAX fit the field but the VM sign-extends them to fit in the 64 bit registers.
        // So `mov64 r1, 0xffffffff` ran as `mov64 r1, -1`. 32-bit ops and `stw` only
        // use the low 32 bits, so they accept up to u32::MAX.
        for instruction in [
            "mov64 r1, 0x100000001",
            "add32 r1, 0x100000000",
            "jeq r1, 0x1ffffffff, +1",
            "jeq32 r1, 0x100000000, +1",
            "stw [r10-8], 0x100000002",
            "stdw [r10-8], -0x80000001",
            "r1 = 0x100000001",
            "if r1 == 0x100000001 goto +1",
            "mov64 r1, 0x80000000",
            "jeq r1, 0xffffffff, +1",
            "jsgt32 r1, 0x100000000, +1",
            "stdw [r10-8], 0xdeadbeef",
            "mov32 r1, -0x80000001",
        ] {
            let source = format!(".globl entrypoint\nentrypoint:\n    {instruction}\n    exit\n");
            let instruction_start = source.find(instruction).unwrap();
            let errors = assemble(&source).unwrap_err();

            assert_eq!(errors.len(), 1, "unexpected errors for `{instruction}`");
            match &errors[0] {
                CompileError::BytecodeError {
                    span, custom_label, ..
                } => {
                    assert_eq!(custom_label.as_deref(), Some("Out of range immediate"));
                    assert_eq!(
                        span,
                        &(instruction_start..instruction_start + instruction.len()),
                        "unexpected span for `{instruction}`"
                    );
                }
                error => panic!("unexpected error for `{instruction}`: {error:?}"),
            }
        }

        // `lddw` carries all 64 bits, the i32 edges still assemble, and 32-bit ops
        // and `stw` take u32 values.
        for instruction in [
            "lddw r1, 0x100000001",
            "lddw r1, 0xffffffff",
            "r1 = 0x100000001 ll",
            "mov64 r1, 0x7fffffff",
            "mov64 r1, -0x80000000",
            "mov64 r1, -1",
            "stw [r10-8], -1",
            "mov32 r1, 0xffffffff",
            "add32 r1, 0xffffffff",
            "jeq32 r1, 0xffffffff, +1",
            "stw [r10-8], 0xffffffff",
            "w1 = 0xffffffff",
        ] {
            let source = format!(".globl entrypoint\nentrypoint:\n    {instruction}\n    exit\n");
            assert!(assemble(&source).is_ok(), "`{instruction}` should assemble");
        }
    }

    #[test]
    fn test_assemble_signed_jump32_immediate_bit_patterns() {
        let assemble_jump = |jump| {
            assemble(&format!(
                ".globl entrypoint\nentrypoint:\n    {jump}\n    exit\n    exit\n"
            ))
            .unwrap()
        };
        for (hex, signed) in [
            ("jsgt32 r1, 0xffffffff, +1", "jsgt32 r1, -1, +1"),
            ("jsge32 r1, 0x80000000, +1", "jsge32 r1, -0x80000000, +1"),
            ("jslt32 r1, 0xffffffff, +1", "jslt32 r1, -1, +1"),
            ("jsle32 r1, 0x80000000, +1", "jsle32 r1, -0x80000000, +1"),
            ("if w1 s> 0xffffffff goto +1", "if w1 s> -1 goto +1"),
        ] {
            assert_eq!(assemble_jump(hex), assemble_jump(signed), "{hex}");
        }
    }

    #[test]
    fn test_assemble_rejects_negative_hex_below_i64_min() {
        for statement in [
            "mov64 r1, -0xffffffffffffffff",
            ".equ BAD, -0x8000000000000001\n    mov64 r1, BAD",
        ] {
            let source = format!(".globl entrypoint\nentrypoint:\n    {statement}\n    exit\n");
            let errors = assemble(&source).unwrap_err();
            assert!(errors.iter().any(|error| {
                matches!(error, CompileError::InvalidNumber { number, .. } if number.starts_with("-0x"))
            }));
        }

        assert!(assemble("entrypoint:\n    lddw r1, 0xffffffffffffffff\n    exit\n").is_ok());
    }

    #[test]
    fn test_assemble_most_negative_offset_and_imm() {
        // Negating 0x8000 or 0x8000000000000000 doesn't fit, so these must match the
        // forms that never negate.
        let assemble_ix = |ix: &str| {
            let source = format!(".equ MIN, -32768\n.equ OFF, 0x8000\nentrypoint:\n{ix}\nexit\n");
            assemble(&source)
        };
        for (ix, same_as) in [
            ("ldxdw r2, [r1-32768]", "ldxdw r2, [r1+MIN]"),
            ("ldxdw r2, [r1-0x8000]", "ldxdw r2, [r1+MIN]"),
            ("ldxdw r2, [r1-OFF]", "ldxdw r2, [r1+MIN]"),
            ("stxdw [r1-32768], r2", "stxdw [r1+MIN], r2"),
            (
                "lddw r1, -0x8000000000000000",
                "lddw r1, -9223372036854775808",
            ),
        ] {
            assert_eq!(
                assemble_ix(ix).unwrap(),
                assemble_ix(same_as).unwrap(),
                "{ix}"
            );
        }
    }

    #[test]
    fn test_assemble_jump_operations() {
        let source = r#"
        .globl entrypoint
        entrypoint:
            jeq r1, 0, +1
            ja +2
        target:
            jne r1, r2, target
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_ok());
    }

    #[test]
    fn test_assemble_jump32_v3() {
        let source = r#"
        .globl entrypoint
        entrypoint:
            jeq32 r1, 0, +1
            jset32 r1, r2, +1
            exit
        "#;
        let assembler = Assembler::new(AssemblerOption::default());
        let result = assembler.assemble(source);
        assert!(result.is_ok());
    }

    #[test]
    fn test_assemble_jump32_v0() {
        let source = r#"
        .globl entrypoint
        entrypoint:
            jeq32 r1, 0, +1
            exit
        "#;
        let assembler = Assembler::new(AssemblerOption::default().with_arch(SbpfArch::V0));
        let result = assembler.assemble(source);
        // jmp32 operations should not work in v0
        assert!(result.is_err());
    }

    #[test]
    fn test_assemble_llvm_jump32_v3() {
        let source = r#"
        .globl entrypoint
        entrypoint:
            if w1 == 0 goto +1
            if w1 & w2 goto +1
            exit
        "#;
        let assembler = Assembler::new(AssemblerOption::default());
        let result = assembler.assemble(source);
        assert!(result.is_ok(),);
    }

    #[test]
    fn test_assemble_llvm_jump32_v0() {
        let source = r#"
        .globl entrypoint
        entrypoint:
            if w1 == 0 goto +1
            exit
        "#;
        let assembler = Assembler::new(AssemblerOption::default().with_arch(SbpfArch::V0));
        let result = assembler.assemble(source);
        // jmp32 operations should not work in v0
        assert!(result.is_err());
    }

    #[test]
    fn test_assemble_offset_expression() {
        let source = r#"
        .globl entrypoint
        .equ BASE, 100
        entrypoint:
            mov64 r1, BASE+10
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_ok());
    }

    #[test]
    fn test_assemble_equ_expression() {
        let source = r#"
        .globl entrypoint
        .equ BASE, 100
        .equ OFFSET, 20
        .equ COMPUTED, BASE
        entrypoint:
            mov64 r1, BASE
            mov64 r2, OFFSET
            mov64 r3, COMPUTED
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_ok());
    }

    #[test]
    fn test_assemble_rejects_label_addresses_in_operand_arithmetic() {
        for (instruction, operand) in [
            ("lddw r1, target + 0", "target + 0"),
            ("lddw r1, target - 1", "target - 1"),
            (
                "lddw r1, target + (end - target)",
                "target + (end - target)",
            ),
            ("lddw r1, target * 1", "target * 1"),
            ("lddw r1, target / 1", "target / 1"),
            ("lddw r1, (target)", "(target)"),
            ("mov64 r1, target + 0", "target + 0"),
            ("r1 = target + 0 ll", "target + 0"),
        ] {
            let source = format!(
                ".globl entrypoint\nentrypoint:\n    {instruction}\n    exit\ntarget:\n    \
                 exit\nend:\n    exit\n"
            );
            let errors = assemble(&source).unwrap_err();
            let start = source.find(operand).unwrap();
            assert!(
                matches!(
                    errors.as_slice(),
                    [CompileError::ArithmeticError { span, .. }]
                        if *span == (start..start + operand.len())
                ),
                "{instruction}: {errors:?}"
            );
        }
    }

    #[test]
    fn test_assemble_bare_labels_and_constant_label_expressions() {
        let program = |instructions| {
            format!(
                ".globl entrypoint\nentrypoint:\n{instructions}\n    exit\n.rodata\nstart: .ascii \
                 \"abc\"\nend: .byte 0\n"
            )
        };
        for arch in [SbpfArch::V0, SbpfArch::V3] {
            let assembler = Assembler::new(AssemblerOption::default().with_arch(arch));
            let expected = assembler
                .assemble(&program(
                    "    lddw r1, start\n    lddw r2, 7\n    mov64 r3, 3",
                ))
                .unwrap();
            for instructions in [
                "    lddw r1, start\n    lddw r2, 2 * (end - start) + 1\n    mov64 r3, (end + 4) \
                 - (start + 4)",
                "    r1 = start ll\n    r2 = 2 * (end - start) + 1 ll\n    r3 = (end + 4) - \
                 (start + 4)",
            ] {
                let result = assembler.assemble(&program(instructions)).unwrap();
                assert_eq!(result, expected, "{arch:?}: {instructions}");
            }
        }
    }

    #[test]
    fn test_assemble_bare_rodata_end_label() {
        // A bare label at the end of `.rodata` has no data line to attach
        // to, but `lddw` must still resolve it, not just `msg_end - msg`.
        let program = |rodata: &str| {
            format!(
                ".globl entrypoint\nentrypoint:\n    lddw r1, msg\n    lddw r2, msg_end\n    \
                 mov64 r3, msg_end - msg\n    exit\n.rodata\n{rodata}\n"
            )
        };
        let bare = program("msg: .ascii \"hello\"\nmsg_end:");
        // Zero-size data at the same offset, so the bytes must match.
        let labelled = program("msg: .ascii \"hello\"\nmsg_end: .ascii \"\"");

        for arch in [SbpfArch::V0, SbpfArch::V3] {
            let options = AssemblerOption::default().with_arch(arch);
            let debug_options = options.clone().with_debug_mode(DebugMode {
                filename: "msg.s".to_string(),
                directory: "/test".to_string(),
            });
            let optimized_options = AssemblerOption {
                arch,
                optimization: OptimizationConfig::enabled(),
                ..Default::default()
            };
            for options in [options, debug_options, optimized_options] {
                let assembler = Assembler::new(options);
                assert_eq!(
                    assembler.assemble(&bare).unwrap(),
                    assembler.assemble(&labelled).unwrap(),
                    "{arch:?}"
                );
            }
        }

        // A rodata relocation can target the bare label too.
        let relocation = ".globl entrypoint\nentrypoint:\n    exit\n.rodata\nptr: .quad \
                          msg_end\nmsg: .ascii \"hello\"\nmsg_end:\n";
        for arch in [SbpfArch::V0, SbpfArch::V3] {
            let assembler = Assembler::new(AssemblerOption::default().with_arch(arch));
            assert!(assembler.assemble(relocation).is_ok(), "{arch:?}");
        }

        // Consecutive bare labels alias the data that follows them.
        let aliased = ".globl entrypoint\nentrypoint:\n    lddw r1, alias\n    lddw r2, msg_end\n    \
                       exit\n.rodata\nalias:\nmsg:\n    .ascii \"hello\"\nmsg_end:\n";
        let direct = aliased.replace("lddw r1, alias", "lddw r1, msg");
        assert_eq!(assemble(aliased).unwrap(), assemble(&direct).unwrap());
    }

    #[test]
    fn test_assemble_bare_rodata_end_label_before_other_data() {
        // The bare `msg_end:` must keep its own offset. It must not attach
        // to the unlabelled `.byte 0x42` after `other:`, which would
        // resolve it one byte late.
        let text = ".globl entrypoint\nentrypoint:\n    lddw r1, msg\n    lddw r2, msg_end\n    \
                    mov64 r3, msg_end - msg\n    exit\n.rodata\n";
        let bare = format!("{text}msg: .ascii \"hi\"\nmsg_end:\nother: .byte 0x41\n.byte 0x42\n");
        let labelled = format!("{text}msg: .ascii \"hi\"\nmsg_end: .byte 0x41\n");
        // A section switch in between must not revive the pending label.
        let switched = format!(
            "{text}msg: .ascii \"hi\"\nmsg_end:\n.text\n.rodata\nother: .byte 0x41\n.byte 0x42\n"
        );

        for arch in [SbpfArch::V0, SbpfArch::V3] {
            let assembler = Assembler::new(AssemblerOption::default().with_arch(arch));
            for source in [&bare, &switched] {
                assert_eq!(
                    assembler.assemble(source).unwrap(),
                    assembler.assemble(&labelled).unwrap(),
                    "{arch:?}: {source}"
                );
            }
        }
    }

    #[test]
    fn test_assemble_label_arithmetic_rodata_length() {
        // The primary use case: compute string length via label subtraction
        let source = r#"
        .globl entrypoint
        .rodata
        msg: .ascii "Hello"
        msg_end:
        .text
        entrypoint:
            lddw r1, msg
            mov64 r2, msg_end - msg
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_ok(), "Failed: {:?}", result.err());
    }

    #[test]
    fn test_assemble_label_arithmetic_with_offset() {
        // Label arithmetic with additional constant offset
        let source = r#"
        .globl entrypoint
        .rodata
        msg: .ascii "Hello!"
        msg_end:
        .text
        entrypoint:
            lddw r1, msg
            mov64 r2, msg_end - msg - 1
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_ok(), "Failed: {:?}", result.err());
    }

    #[test]
    fn test_assemble_label_arithmetic_text_section() {
        // Label arithmetic works in the text section too
        let source = r#"
        .globl entrypoint
        entrypoint:
            mov64 r1, 1
        middle:
            mov64 r2, 2
        end:
            mov64 r3, end - entrypoint
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_ok(), "Failed: {:?}", result.err());
    }

    #[test]
    fn test_assemble_label_arithmetic_forward_reference() {
        // Text section before rodata — forward references to rodata labels
        let source = r#"
        .globl entrypoint
        entrypoint:
            lddw r1, message
            mov64 r2, message_end - message
            call sol_log_
            exit
            lddw r10, 1
        .rodata
            message: .ascii "Hello, Solana!"
            message_end:
        "#;
        let result = assemble(source);
        assert!(
            result.is_ok(),
            "Forward reference failed: {:?}",
            result.err()
        );
    }

    #[test]
    fn test_assemble_label_arithmetic_multiline_rodata() {
        // Rodata label and directive on separate lines (as from macro expansion)
        let source = r#"
        .globl entrypoint
        entrypoint:
            lddw r1, message
            mov64 r2, message_end - message
            call sol_log_
            exit
        .rodata
        message:
            .ascii "Hello, Solana!"
        message_end:
        "#;
        let result = assemble(source);
        assert!(
            result.is_ok(),
            "Multi-line rodata failed: {:?}",
            result.err()
        );
    }

    #[test]
    fn test_assemble_label_arithmetic_macro_e2e() {
        // Full end-to-end test with macro expansion + label arithmetic
        let source = r#"
.macro DEF_STR name, text
\name:
    .ascii \text
\name\()_end:
.endm

.macro SOL_LOG name
    lddw r1, \name
    mov64 r2, \name\()_end - \name
    call sol_log_
.endm

.globl entrypoint
entrypoint:
    SOL_LOG message
    exit
.rodata
    DEF_STR message, "Hello, Solana!"
"#;
        let assembler = Assembler::new(AssemblerOption::default());
        let result = assembler.assemble_with_preprocess(source, "test.s", None);
        assert!(result.is_ok(), "Macro e2e failed: {:?}", result.err());
    }

    #[test]
    fn test_assemble_macro_call_with_trailing_comment() {
        // The comment must not become part of the last argument: `\b - \a`
        // would expand to `4 ; r2 = 3 - 1` and assemble as `mov64 r2, 4`.
        let source = r#"
.macro SUB_LEN a, b
    mov64 r2, \b - \a
.endm
.globl entrypoint
entrypoint:
    SUB_LEN 1, 4 ; r2 = 3
    exit
"#;
        let assembler = Assembler::new(AssemblerOption::default());
        let result = assembler.assemble_with_preprocess(source, "test.s", None);
        let expected = assemble(".globl entrypoint\nentrypoint:\n    mov64 r2, 3\n    exit\n");
        assert_eq!(result.unwrap(), expected.unwrap());
    }

    #[test]
    fn test_assemble_label_before_macro_call() {
        // `start: SET r0, 5` used to take `rt: SET r0` as the register and
        // drop the label.
        let source = r#"
.macro SET reg, val
    mov64 \reg, \val
.endm
.globl entrypoint
entrypoint:
    ja start
start: SET r0, 5
    exit
"#;
        let assembler = Assembler::new(AssemblerOption::default());
        let result = assembler.assemble_with_preprocess(source, "test.s", None);
        let expected = assemble(
            ".globl entrypoint\nentrypoint:\n    ja start\nstart:\n    mov64 r0, 5\n    exit\n",
        );
        assert_eq!(result.unwrap(), expected.unwrap());
    }

    #[test]
    fn test_assemble_directives_with_trailing_comments() {
        let source = r#"
.macro TWICE x # repeats x
.rept 2 // twice
    mov64 r1, \x
.endr ; rept
.endm # TWICE
.globl entrypoint
entrypoint:
.if 1 # always
    TWICE 7
.endif ; if
.if 0 // never
    mov64 r0, 1
.else # otherwise
.irp reg, r3, r4 ; each
    mov64 \reg, 2
.endr // irp
.endif # if/else
    exit
"#;
        let assembler = Assembler::new(AssemblerOption::default());
        let result = assembler.assemble_with_preprocess(source, "test.s", None);
        let expected = assemble(
            r#"
.globl entrypoint
entrypoint:
    mov64 r1, 7
    mov64 r1, 7
    mov64 r3, 2
    mov64 r4, 2
    exit
"#,
        );
        assert_eq!(result.unwrap(), expected.unwrap());
    }

    #[test]
    fn test_assemble_label_arithmetic_cross_section_error() {
        for operand in ["msg - entrypoint", "(msg + 0) - (entrypoint + 0)"] {
            let source = format!(
                r#"
        .globl entrypoint
        .rodata
        msg: .ascii "Hello"
        .text
        entrypoint:
            mov64 r1, {operand}
            exit
        "#
            );
            assert!(matches!(
                assemble(&source).unwrap_err().as_slice(),
                [CompileError::CrossSectionArithmetic { .. }]
            ));
        }
    }

    #[test]
    fn test_assemble_label_arithmetic_complex_expression() {
        // More complex expression with multiple rodata entries
        let source = r#"
        .globl entrypoint
        .rodata
        str1: .ascii "Hello"
        str2: .ascii " World"
        str2_end:
        .text
        entrypoint:
            lddw r1, str2
            mov64 r2, str2_end - str2
            exit
        "#;
        let result = assemble(source);
        assert!(result.is_ok(), "Failed: {:?}", result.err());
    }

    #[test]
    fn test_parse_error_column_through_preprocess() {
        // Verify the column offset is correctly computed through the
        // preprocessing pipeline so errors point at the invalid token,
        // not at the label before it.
        let source = ".globl e\ne:\n    exit\n.rodata\n    thing1: .bogus 5\n";
        let assembler = Assembler::new(AssemblerOption::default());
        let result = assembler.assemble_with_preprocess(source, "test.s", None);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        let err = &errors.errors[0];
        let origin = err.origin.as_ref().expect("Expected origin");
        let registry = &errors.file_registry;

        // Verify the column points at ".bogus", not "thing1"
        let col = err.column.expect("Expected column info");
        let line_start = registry.line_byte_offset(origin.file_id, origin.line);
        let content = registry.content(origin.file_id);
        let at_col = &content[line_start + col..];
        assert!(
            at_col.starts_with(".bogus"),
            "Expected column to point at '.bogus', but points at: '{}'",
            &at_col[..at_col.len().min(20)]
        );
    }

    #[test]
    fn test_parse_error_column_with_include_and_macros() {
        // Simulate the user's actual scenario: .include with macros,
        // then an invalid directive on a later line.
        use std::collections::HashMap;

        struct TestResolver {
            files: HashMap<String, String>,
        }
        impl FileResolver for TestResolver {
            fn resolve(&self, path: &str, _base: &str) -> Result<String, std::io::Error> {
                self.files.get(path).cloned().ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!("not found: {}", path),
                    )
                })
            }
        }

        let mut files = HashMap::new();
        files.insert(
            "syscalls/sol_log.s".to_string(),
            r#".macro SOL_LOG name
    lddw r1, \name
    mov64 r2, \name\()_end - \name
    call sol_log_
.endm

.macro DEF_STR name, text
\name:
    .ascii \text
\name\()_end:
.endm
"#
            .to_string(),
        );

        let source = r#".include "syscalls/sol_log.s"
.globl e
e:
    SOL_LOG message
.rodata
    DEF_STR message, "TEST"
    thing2: .int 1
    thing1: .bogus "text"
"#;
        let resolver = TestResolver { files };
        let assembler = Assembler::new(AssemblerOption::default());
        let result = assembler.assemble_with_preprocess(source, "main.s", Some(&resolver));
        assert!(result.is_err());
        let errors = result.unwrap_err();
        let err = &errors.errors[0];
        let origin = err.origin.as_ref().expect("Expected origin");
        let registry = &errors.file_registry;

        // Verify origin points to main.s, not the included file
        assert_eq!(registry.path(origin.file_id), "main.s");

        // Verify the column points at ".bogus"
        let col = err.column.expect("Expected column info");
        let line_start = registry.line_byte_offset(origin.file_id, origin.line);
        let content = registry.content(origin.file_id);
        let at_col = &content[line_start + col..];
        assert!(
            at_col.starts_with(".bogus"),
            "Expected column to point at '.bogus', but at line {} col {}, points at: '{}'",
            origin.line,
            col,
            &at_col[..at_col.len().min(20)]
        );
    }

    #[test]
    fn test_macro_body_error_points_at_body_line() {
        // Errors inside a macro body used to point at the `.macro` line.
        let source = r#".macro SET reg, val
    mov64 r0, 1
    mov64 \reg, \val
.endm
.globl entrypoint
entrypoint:
    SET r0, xyz
    exit
"#;
        let assembler = Assembler::new(AssemblerOption::default());
        let errors = assembler
            .assemble_with_preprocess(source, "test.s", None)
            .unwrap_err();
        let origin = errors.errors[0].origin.as_ref().unwrap();
        assert_eq!(origin.line, 3);
        let expansion = origin.macro_expansion.as_ref().unwrap();
        assert_eq!(expansion.invocation_origin.line, 7);
    }

    #[test]
    fn test_assemble_with_debug_data() {
        let source = r#".equ MSG_LEN, 14

.globl entrypoint
entrypoint:
  lddw r1, message
  mov64 r2, MSG_LEN
  call sol_log_
  exit
.rodata
  message: .ascii "Hello, Solana!"
"#;
        let result = assemble_with_debug_data(source, "hello_solana.s", "/tmp");
        assert!(result.is_ok());
        let bytecode = result.unwrap();

        // Verify the ELF has all debug sections.
        let bytecode_str = String::from_utf8_lossy(&bytecode);
        assert!(
            bytecode_str.contains(".debug_abbrev"),
            "Missing .debug_abbrev section"
        );
        assert!(
            bytecode_str.contains(".debug_info"),
            "Missing .debug_info section"
        );
        assert!(
            bytecode_str.contains(".debug_line"),
            "Missing .debug_line section"
        );
        assert!(
            bytecode_str.contains(".debug_line_str"),
            "Missing .debug_line_str section"
        );
    }
}
