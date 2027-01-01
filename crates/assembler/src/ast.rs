use {
    crate::{
        CompileError, SbpfArch,
        astnode::{ASTNode, ROData, reserve_synthetic_label},
        dynsym::{DynamicSymbolMap, RelDynMap, RelocationType},
        header::ProgramHeader,
        optimizer,
        parser::{ProgramLayout, Token},
        section::{CodeSection, DataSection},
    },
    either::Either,
    sbpf_common::{
        OpcodeGroup, OpcodeTable,
        errors::SBPFError,
        inst_param::{Number, Register},
        instruction::Instruction,
        opcode::Opcode,
    },
    std::{
        collections::{HashMap, HashSet},
        path::PathBuf,
    },
    syscall_map::murmur3_32,
};

type LabelOffsetMap = HashMap<String, u64>;
type NumericLabel = (String, u64, usize);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RodataRelocation {
    // Offset of the relocation in rodata
    pub offset: u64,
    // Target label whose address should be written at the relocation offset
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OptimizationConfig {
    Disabled,
    /// Runs all optimizations: dead-function elimination, then the ALU32
    /// extension fix-up. The fix-up assumes the input follows eBPF semantics
    /// (LLVM / sbpf-linker output), where every ALU32 op zero-extends, and
    /// rewrites `add32`/`sub32`/`mul32` to keep that behaviour under SBPF.
    Enabled {
        cfg_dump_dir: Option<PathBuf>,
    },
}

impl Default for OptimizationConfig {
    fn default() -> Self {
        Self::disabled()
    }
}

impl OptimizationConfig {
    pub fn disabled() -> Self {
        Self::Disabled
    }

    pub fn enabled() -> Self {
        Self::Enabled { cfg_dump_dir: None }
    }

    pub fn with_cfg_dump_dir(self, path: impl Into<PathBuf>) -> Self {
        match self {
            Self::Enabled { .. } => Self::Enabled {
                cfg_dump_dir: Some(path.into()),
            },
            Self::Disabled => Self::Disabled,
        }
    }
}

#[derive(Default, Debug)]
pub struct AST {
    pub nodes: Vec<ASTNode>,
    pub rodata_nodes: Vec<ASTNode>,

    function_entries: HashSet<String>,
    text_size: u64,
    rodata_size: u64,
    rodata_alignment: u64,
    rodata_relocations: Vec<RodataRelocation>,
}

impl AST {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_function_entry(&mut self, name: String) {
        self.function_entries.insert(name);
    }

    pub fn add_rodata_relocation(&mut self, offset: u64, target: String) {
        self.rodata_relocations
            .push(RodataRelocation { offset, target });
    }

    pub(crate) fn function_entries(&self) -> &HashSet<String> {
        &self.function_entries
    }

    pub(crate) fn rodata_relocations(&self) -> &[RodataRelocation] {
        &self.rodata_relocations
    }

    //
    pub fn set_text_size(&mut self, text_size: u64) {
        self.text_size = text_size;
    }

    //
    pub fn set_rodata_size(&mut self, rodata_size: u64) {
        self.rodata_size = rodata_size;
    }

    /// Sets the alignment the start of rodata needs, the largest alignment of
    /// anything placed in it. Only v0 uses it: there rodata comes right after
    /// the text, so its start depends on the final text size.
    pub fn set_rodata_alignment(&mut self, alignment: u64) {
        self.rodata_alignment = alignment;
    }

    //
    pub fn get_instruction_at_offset(&mut self, offset: u64) -> Option<&mut Instruction> {
        self.nodes
            .iter_mut()
            .find(|node| match node {
                ASTNode::Instruction {
                    instruction: _,
                    offset: inst_offset,
                    ..
                } => offset == *inst_offset,
                _ => false,
            })
            .map(|node| match node {
                ASTNode::Instruction { instruction, .. } => instruction,
                _ => panic!("Expected Instruction node"),
            })
    }

    //
    pub fn get_rodata_at_offset(&self, offset: u64) -> Option<&ROData> {
        self.rodata_nodes
            .iter()
            .find(|node| match node {
                ASTNode::ROData {
                    rodata: _,
                    offset: rodata_offset,
                    ..
                } => offset == *rodata_offset,
                _ => false,
            })
            .map(|node| match node {
                ASTNode::ROData { rodata, .. } => rodata,
                _ => panic!("Expected ROData node"),
            })
    }

    /// Resolve numeric label references (like "2f" or "1b")
    pub(crate) fn resolve_numeric_label(
        label_ref: &str,
        current_idx: usize,
        numeric_labels: &[NumericLabel],
    ) -> Option<u64> {
        if let Some(direction) = label_ref.chars().last()
            && (direction == 'f' || direction == 'b')
        {
            let label_num = &label_ref[..label_ref.len() - 1];

            if direction == 'f' {
                // search forward from current position
                for (name, offset, node_idx) in numeric_labels {
                    if name == label_num && *node_idx > current_idx {
                        return Some(*offset);
                    }
                }
            } else {
                // search backward from current position
                for (name, offset, node_idx) in numeric_labels.iter().rev() {
                    if name == label_num && *node_idx < current_idx {
                        return Some(*offset);
                    }
                }
            }
        }
        None
    }
}

pub fn build_program(
    mut ast: AST,
    arch: SbpfArch,
    optimization: OptimizationConfig,
) -> Result<ProgramLayout, Vec<CompileError>> {
    let input_text_size = ast.text_size;
    record_instruction_origins(&mut ast);
    let optimization = run_optimizations(&mut ast, &optimization);
    let mut errors = optimization.errors;

    let program_is_static = arch.is_v3()
        || (ast.rodata_relocations.is_empty()
            && !ast.nodes.iter().any(|node| {
                matches!(node, ASTNode::Instruction { instruction: inst, .. }
                    if inst.is_syscall()
                    || (inst.opcode == Opcode::Lddw && matches!(&inst.imm, Some(Either::Left(_)))))
            }));
    let alignment_padding = if arch.is_v3() {
        0
    } else {
        align_v0_rodata(&mut ast, program_is_static)
    };
    let (label_offset_map, numeric_labels) = label_offset_map(&ast);

    let label_resolution = resolve_label_references(
        &mut ast,
        arch,
        program_is_static,
        &label_offset_map,
        &numeric_labels,
    );
    errors.extend(label_resolution.errors);
    // Only a program that is otherwise ready to encode is validated, so an
    // unresolved label is not reported a second time as a malformed operand.
    if errors.is_empty() {
        errors.extend(validate_instructions(&ast));
    }

    optimizer::remove_temp_control_flow_target_labels(
        &mut ast.nodes,
        &optimization.labels_to_remove,
    );

    if !errors.is_empty() {
        Err(errors)
    } else {
        let mut data_section =
            DataSection::new(std::mem::take(&mut ast.rodata_nodes), ast.rodata_size);
        data_section.alignment_padding = alignment_padding;
        Ok(ProgramLayout {
            code_section: CodeSection::new(std::mem::take(&mut ast.nodes), ast.text_size)
                .with_arch(arch),
            data_section,
            dynamic_symbols: label_resolution.dynamic_symbols,
            relocation_data: label_resolution.relocations,
            prog_is_static: program_is_static,
            arch,
            input_text_size,
            function_entries: ast.function_entries.clone(),
            debug_sections: Vec::default(),
        })
    }
}

/// Records each instruction's offset as its origin, so that the layout the
/// optimizer produces can be traced back to the input layout.
fn record_instruction_origins(ast: &mut AST) {
    for node in &mut ast.nodes {
        if let ASTNode::Instruction { offset, origin, .. } = node {
            *origin = Some(*offset);
        }
    }
}

/// On v0 rodata starts after the ELF header, the program headers and the text,
/// which only makes it 8-aligned. Zero bytes in front of it move every rodata
/// entry to an address that keeps the alignment it was laid out with.
/// Returns the number of bytes inserted.
fn align_v0_rodata(ast: &mut AST, program_is_static: bool) -> u64 {
    if ast.rodata_alignment <= 1
        || !ast
            .rodata_nodes
            .iter()
            .any(|node| matches!(node, ASTNode::ROData { .. }))
    {
        return 0;
    }
    let program_headers = if program_is_static { 0 } else { 3 };
    let start = 64 + program_headers * 56 + ast.text_size;
    let padding = start.next_multiple_of(ast.rodata_alignment) - start;
    if padding == 0 {
        return 0;
    }
    for node in &mut ast.rodata_nodes {
        match node {
            ASTNode::ROData { offset, .. } | ASTNode::Label { offset, .. } => {
                *offset += padding;
            }
            _ => {}
        }
    }
    for relocation in &mut ast.rodata_relocations {
        relocation.offset += padding;
    }
    let name = reserve_synthetic_label(
        String::from(".rodata.__v0_align"),
        &mut reserved_label_names(ast),
    );
    ast.rodata_nodes.insert(
        0,
        ASTNode::ROData {
            rodata: ROData {
                name,
                args: vec![
                    Token::Directive(String::from("byte"), 0..1),
                    Token::VectorLiteral(vec![Number::Int(0); padding as usize], 0..1),
                ],
                span: 0..1,
            },
            offset: 0,
        },
    );
    ast.rodata_size += padding;
    padding
}

fn reserved_label_names(ast: &AST) -> HashSet<String> {
    let mut names: HashSet<_> = ast
        .rodata_relocations
        .iter()
        .map(|relocation| relocation.target.clone())
        .collect();
    for node in ast.nodes.iter().chain(&ast.rodata_nodes) {
        match node {
            ASTNode::Label { label, .. } => {
                names.insert(label.name.clone());
            }
            ASTNode::ROData { rodata, .. } => {
                names.insert(rodata.name.clone());
            }
            ASTNode::GlobalDecl { global_decl } => {
                names.insert(global_decl.entry_label.clone());
            }
            ASTNode::Instruction { instruction, .. } => {
                if let Some(Either::Left(label)) = &instruction.off {
                    names.insert(label.clone());
                }
                if let Some(Either::Left(label)) = &instruction.imm {
                    names.insert(label.clone());
                }
            }
            _ => {}
        }
    }
    names
}

/// Checks every instruction's operands against its opcode group before
/// encoding, so an instruction no pass rewrote (e.g. a signed `div` when the
/// optimizer is disabled) is rejected instead of encoded with wrong semantics.
fn validate_instructions(ast: &AST) -> Vec<CompileError> {
    ast.nodes
        .iter()
        .filter_map(|node| match node {
            ASTNode::Instruction { instruction, .. } => {
                instruction.opcode.group().validate_fn()(instruction).err()
            }
            _ => None,
        })
        .map(
            |SBPFError::BytecodeError {
                 error,
                 span,
                 custom_label,
             }| CompileError::BytecodeError {
                error,
                span,
                custom_label,
            },
        )
        .collect()
}

#[derive(Default)]
struct OptimizationOutcome {
    labels_to_remove: HashSet<String>,
    errors: Vec<CompileError>,
}

fn run_optimizations(ast: &mut AST, config: &OptimizationConfig) -> OptimizationOutcome {
    let OptimizationConfig::Enabled { cfg_dump_dir } = config else {
        return OptimizationOutcome::default();
    };

    // Normalize numeric and relative control-flow targets to labels before running
    // CFG-based optimizations. Synthetic labels are tracked so they can be removed
    // after optimization, and the pass is skipped if normalization fails.
    let canonicalized_targets =
        optimizer::canonicalize_control_flow_targets(&mut ast.nodes, &ast.rodata_nodes);
    let labels_to_remove = canonicalized_targets.labels_to_remove;
    let mut errors = Vec::new();

    if canonicalized_targets.errors.is_empty() {
        if let Some(dump_dir) = cfg_dump_dir.as_deref() {
            let mut dump_errors = Vec::new();
            if let Err(error) = std::fs::create_dir_all(dump_dir) {
                dump_errors.push((dump_dir.to_path_buf(), error));
                optimizer::optimize(ast);
            } else {
                optimizer::optimize_with_observer(ast, |stage, cfg| {
                    let path = dump_dir.join(stage.file_name());
                    if let Err(error) = std::fs::write(&path, sbpf_analyze::dump_cfg(cfg)) {
                        dump_errors.push((path, error));
                    }
                });
            }
            for (path, error) in dump_errors {
                errors.push(CompileError::BytecodeError {
                    error: format!("failed to write CFG dump '{}': {error}", path.display()),
                    span: 0..0,
                    custom_label: None,
                });
            }
        } else {
            optimizer::optimize(ast);
        }
    }

    OptimizationOutcome {
        labels_to_remove,
        errors,
    }
}

#[derive(Default)]
struct LabelResolution {
    dynamic_symbols: DynamicSymbolMap,
    relocations: RelDynMap,
    errors: Vec<CompileError>,
}

fn resolve_label_references(
    ast: &mut AST,
    arch: SbpfArch,
    program_is_static: bool,
    label_offset_map: &LabelOffsetMap,
    numeric_labels: &[NumericLabel],
) -> LabelResolution {
    let mut relocations = RelDynMap::new();
    let mut dynamic_symbols = DynamicSymbolMap::new();
    let mut errors = Vec::new();

    // Resolve both static and dynamic syscalls.
    for node in ast.nodes.iter_mut() {
        if let ASTNode::Instruction {
            instruction: inst,
            offset,
            ..
        } = node
            && inst.is_syscall()
            && let Some(Either::Left(syscall_name)) = &inst.imm
        {
            let syscall_name = syscall_name.clone();
            if arch.is_v3() {
                // Static syscall: src = 0, imm = hash
                inst.src = Some(Register { n: 0 });
                inst.imm = Some(Either::Right(Number::Int(murmur3_32(&syscall_name) as i64)));
            } else {
                // Dynamic syscall: src = 1, imm = -1
                inst.src = Some(Register { n: 1 });
                inst.imm = Some(Either::Right(Number::Int(-1)));

                // Add relocation for dynamic syscall
                relocations.add_rel_dyn(*offset, RelocationType::RSbfSyscall, syscall_name.clone());
                dynamic_symbols.add_call_target(syscall_name.clone(), *offset);
            }
        }
    }

    for (idx, node) in ast.nodes.iter_mut().enumerate() {
        if let ASTNode::Instruction {
            instruction: inst,
            offset,
            ..
        } = node
        {
            // For jump/call instructions, replace label with relative offsets
            if inst.is_jump()
                && let Some(Either::Left(label)) = &inst.off
            {
                let target_offset = if let Some(offset) = label_offset_map.get(label) {
                    Some(*offset)
                } else {
                    // Handle numeric label references
                    AST::resolve_numeric_label(label, idx, numeric_labels)
                };

                if let Some(target_offset) = target_offset {
                    let rel_offset = (target_offset as i64 - *offset as i64) / 8 - 1;
                    if i16::try_from(rel_offset).is_err() {
                        errors.push(CompileError::BytecodeError {
                            error: format!(
                                "jump target '{label}' is {rel_offset} instructions away, which \
                                 is outside {}..={}",
                                i16::MIN,
                                i16::MAX
                            ),
                            span: inst.span.clone(),
                            custom_label: Some("Branch target out of range".to_string()),
                        });
                    }
                    inst.off = Some(Either::Right(rel_offset as i16));
                }
            } else if inst.opcode == Opcode::Call
                && let Some(Either::Left(label)) = &inst.imm
                && let Some(target_offset) = label_offset_map.get(label)
            {
                let rel_offset = (*target_offset as i64 - *offset as i64) / 8 - 1;
                inst.src = Some(Register { n: 1 });
                inst.imm = Some(Either::Right(Number::Int(rel_offset)));
            }

            if inst.opcode == Opcode::Lddw
                && let Some(Either::Left(name)) = &inst.imm
            {
                let label = name.clone();
                // Add relocation for lddw (only for v0)
                if !arch.is_v3() {
                    relocations.add_rel_dyn(*offset, RelocationType::RSbf64Relative, label.clone());
                }

                if let Some(target_offset) = label_offset_map.get(&label) {
                    let abs_offset = if arch.is_v3() {
                        if *target_offset >= ast.text_size {
                            (ProgramHeader::V3_RODATA_VADDR + *target_offset - ast.text_size) as i64
                        } else {
                            (ProgramHeader::V3_BYTECODE_VADDR + *target_offset) as i64
                        }
                    } else {
                        let ph_count = if program_is_static { 1 } else { 3 };
                        let ph_offset = 64 + (ph_count as u64 * 56) as i64;
                        *target_offset as i64 + ph_offset
                    };
                    // Replace label with immediate value
                    inst.imm = Some(Either::Right(Number::Addr(abs_offset)));
                }
            }

            // Check if any identifier in `inst.off` or `inst.imm` is unresolved.
            if let Some(Either::Left(label)) = &inst.off {
                errors.push(CompileError::UndefinedLabel {
                    label: label.clone(),
                    span: inst.span.clone(),
                    custom_label: None,
                });
            }
            if let Some(Either::Left(label)) = &inst.imm {
                errors.push(CompileError::UndefinedLabel {
                    label: label.clone(),
                    span: inst.span.clone(),
                    custom_label: None,
                });
            }
        }
    }

    // Set entry point offset if a GlobalDecl was specified
    let entry_decl = ast.nodes.iter().find_map(|node| {
        if let ASTNode::GlobalDecl { global_decl } = node {
            Some(global_decl)
        } else {
            None
        }
    });
    if let Some(decl) = entry_decl {
        if let Some(&offset) = label_offset_map.get(&decl.entry_label) {
            dynamic_symbols.add_entry_point(decl.entry_label.clone(), offset);
        } else {
            errors.push(CompileError::UndefinedLabel {
                label: decl.entry_label.clone(),
                span: decl.span.clone(),
                custom_label: Some("Undefined entry point label".to_string()),
            });
        }
    }

    // Resolve rodata relocations and write their target addresses.
    for relocation in &ast.rodata_relocations {
        let Some(&target_offset) = label_offset_map.get(&relocation.target) else {
            errors.push(CompileError::UndefinedLabel {
                label: relocation.target.clone(),
                span: 0..0,
                custom_label: None,
            });
            continue;
        };
        let value = if arch.is_v3() {
            if target_offset >= ast.text_size {
                ProgramHeader::V3_RODATA_VADDR + target_offset - ast.text_size
            } else {
                ProgramHeader::V3_BYTECODE_VADDR + target_offset
            }
        } else {
            let ph_count = if program_is_static { 1 } else { 3 };
            (64 + ph_count * 56 + target_offset) << 32
        };

        let mut written = false;
        for node in &mut ast.rodata_nodes {
            let ASTNode::ROData { rodata, offset } = node else {
                continue;
            };
            let is_quad = match rodata.args.first() {
                Some(Token::Directive(directive, _)) => directive == "quad",
                _ => continue,
            };
            let Some(Token::VectorLiteral(bytes, _)) = rodata.args.get_mut(1) else {
                continue;
            };
            let Some(relocation_offset_in_node) = relocation.offset.checked_sub(*offset) else {
                continue;
            };

            // Write the target address at the relocation offset.
            if is_quad {
                // Replace one 8-byte element
                if relocation_offset_in_node % 8 == 0
                    && let Some(relocation_value) =
                        bytes.get_mut((relocation_offset_in_node / 8) as usize)
                {
                    *relocation_value = Number::Int(value as i64);
                    written = true;
                    break;
                }
            } else {
                // Replace individual byte elements
                if let Some(relocation_bytes) = bytes.get_mut(
                    relocation_offset_in_node as usize..relocation_offset_in_node as usize + 8,
                ) {
                    for (byte, value) in relocation_bytes.iter_mut().zip(value.to_le_bytes()) {
                        *byte = Number::Int(i64::from(value));
                    }
                    written = true;
                    break;
                }
            }
        }

        if !written {
            errors.push(CompileError::BytecodeError {
                error: format!(
                    "could not apply rodata relocation at offset {}",
                    relocation.offset
                ),
                span: 0..0,
                custom_label: None,
            });
            continue;
        }

        if !arch.is_v3() {
            relocations.add_rel_dyn(
                ast.text_size + relocation.offset,
                RelocationType::RSbf64Relative,
                String::new(),
            );
        }
    }

    LabelResolution {
        dynamic_symbols,
        relocations,
        errors,
    }
}

fn label_offset_map(ast: &AST) -> (LabelOffsetMap, Vec<NumericLabel>) {
    let mut label_offset_map = HashMap::new();
    let mut numeric_labels = Vec::new();

    for (idx, node) in ast.nodes.iter().enumerate() {
        if let ASTNode::Label { label, offset } = node {
            label_offset_map.insert(label.name.clone(), *offset);
            numeric_labels.push((label.name.clone(), *offset, idx));
        }
    }

    for node in &ast.rodata_nodes {
        match node {
            ASTNode::ROData { rodata, offset } => {
                label_offset_map.insert(rodata.name.clone(), *offset + ast.text_size);
            }
            // Bare labels, such as end labels with no data of their own.
            ASTNode::Label { label, offset } => {
                label_offset_map.insert(label.name.clone(), *offset + ast.text_size);
            }
            _ => {}
        }
    }

    (label_offset_map, numeric_labels)
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        crate::{astnode::Label, parser::Token, section::Section},
    };

    #[test]
    fn test_ast_new() {
        let ast = AST::new();
        assert!(ast.nodes.is_empty());
        assert!(ast.rodata_nodes.is_empty());
        assert_eq!(ast.text_size, 0);
        assert_eq!(ast.rodata_size, 0);
    }

    #[test]
    fn test_ast_set_sizes() {
        let mut ast = AST::new();
        ast.set_text_size(100);
        ast.set_rodata_size(50);
        assert_eq!(ast.text_size, 100);
        assert_eq!(ast.rodata_size, 50);
    }

    #[test]
    fn test_get_instruction_at_offset() {
        let mut ast = AST::new();
        ast.nodes
            .push(instruction_node(Opcode::Exit, 0, None, None));

        let found = ast.get_instruction_at_offset(0);
        assert!(found.is_some());
        assert_eq!(found.unwrap().opcode, Opcode::Exit);

        let not_found = ast.get_instruction_at_offset(8);
        assert!(not_found.is_none());
    }

    #[test]
    fn test_get_rodata_at_offset() {
        let mut ast = AST::new();
        let rodata = ROData {
            name: "data".to_string(),
            args: vec![
                Token::Directive("ascii".to_string(), 0..5),
                Token::StringLiteral("test".to_string(), 6..12),
            ],
            span: 0..12,
        };
        ast.rodata_nodes.push(ASTNode::ROData {
            rodata: rodata.clone(),
            offset: 0,
        });

        let found = ast.get_rodata_at_offset(0);
        assert!(found.is_some());
        assert_eq!(found.unwrap().name, "data");
    }

    #[test]
    fn test_resolve_numeric_label_forward() {
        let numeric_labels = vec![("1".to_string(), 16, 2), ("2".to_string(), 32, 4)];

        let result = AST::resolve_numeric_label("1f", 0, &numeric_labels);
        assert_eq!(result, Some(16));

        let result = AST::resolve_numeric_label("2f", 3, &numeric_labels);
        assert_eq!(result, Some(32));
    }

    #[test]
    fn test_resolve_numeric_label_backward() {
        let numeric_labels = vec![("1".to_string(), 16, 2), ("2".to_string(), 32, 4)];

        let result = AST::resolve_numeric_label("1b", 3, &numeric_labels);
        assert_eq!(result, Some(16));

        let result = AST::resolve_numeric_label("2b", 5, &numeric_labels);
        assert_eq!(result, Some(32));
    }

    #[test]
    fn test_canonicalize_numeric_jump_target_to_label() {
        let mut nodes = vec![
            instruction_node(Opcode::Ja, 0, Some(Either::Left("1f".to_string())), None),
            label_node("1", 8),
            instruction_node(Opcode::Exit, 8, None, None),
        ];

        let canonicalized = optimizer::canonicalize_control_flow_targets(&mut nodes, &[]);

        assert!(canonicalized.errors.is_empty());
        assert!(canonicalized.labels_to_remove.is_empty());
        let ASTNode::Instruction { instruction, .. } = &nodes[0] else {
            panic!("expected instruction");
        };
        assert_eq!(instruction.off, Some(Either::Left("1".to_string())));
    }

    #[test]
    fn test_canonicalize_relative_jump_target_to_synthetic_label() {
        let mut nodes = vec![
            instruction_node(Opcode::Ja, 0, Some(Either::Right(1)), None),
            instruction_node(Opcode::Exit, 8, None, None),
            instruction_node(Opcode::Exit, 16, None, None),
        ];

        let canonicalized = optimizer::canonicalize_control_flow_targets(&mut nodes, &[]);

        assert!(canonicalized.errors.is_empty());
        assert_eq!(canonicalized.labels_to_remove.len(), 1);

        let ASTNode::Instruction { instruction, .. } = &nodes[0] else {
            panic!("expected instruction");
        };
        let Some(Either::Left(label)) = &instruction.off else {
            panic!("expected canonical label target");
        };
        assert!(label.starts_with("temp_"));
        assert!(canonicalized.labels_to_remove.contains(label));
        assert!(
            matches!(&nodes[2], ASTNode::Label { label: target_label, offset }
                if target_label.name == *label && *offset == 16)
        );
    }

    #[test]
    fn test_canonicalize_rejects_invalid_relative_jump_target() {
        let mut nodes = vec![
            instruction_node(Opcode::Ja, 0, Some(Either::Right(1)), None),
            instruction_node(Opcode::Exit, 8, None, None),
        ];

        let canonicalized = optimizer::canonicalize_control_flow_targets(&mut nodes, &[]);

        assert_eq!(canonicalized.errors.len(), 1);
        assert!(canonicalized.labels_to_remove.is_empty());
        assert_eq!(nodes.len(), 2);
        let ASTNode::Instruction { instruction, .. } = &nodes[0] else {
            panic!("expected instruction");
        };
        assert_eq!(instruction.off, Some(Either::Right(1)));
    }

    #[test]
    fn test_dce_recomputes_relative_call_target_after_removing_code() {
        let mut ast = AST::new();
        ast.add_function_entry("entrypoint".to_string());
        ast.add_function_entry("dead".to_string());
        ast.add_function_entry("target".to_string());
        ast.nodes = vec![
            label_node("entrypoint", 0),
            internal_call_node(0, 2),
            instruction_node(Opcode::Exit, 8, None, None),
            label_node("dead", 16),
            instruction_node(Opcode::Exit, 16, None, None),
            label_node("target", 24),
            instruction_node(Opcode::Exit, 24, None, None),
        ];
        ast.set_text_size(32);

        let program_layout =
            build_program(ast, SbpfArch::V0, OptimizationConfig::enabled()).unwrap();
        let nodes = program_layout.code_section.get_nodes();

        assert_eq!(
            nodes
                .iter()
                .filter(|node| matches!(node, ASTNode::Instruction { .. }))
                .count(),
            3
        );
        assert!(matches!(
            &nodes[1],
            ASTNode::Instruction { instruction, offset, .. }
                if instruction.opcode == Opcode::Call
                    && instruction.src == Some(Register { n: 1 })
                    && instruction.imm == Some(Either::Right(Number::Int(1)))
                    && *offset == 0
        ));
        assert!(matches!(
            &nodes[3],
            ASTNode::Label { label, offset } if label.name == "target" && *offset == 16
        ));
    }

    #[test]
    fn test_optimize_ast_removes_temp_jump_target_labels() {
        let mut ast = AST::new();
        ast.nodes = vec![
            instruction_node(Opcode::Ja, 0, Some(Either::Right(1)), None),
            instruction_node(Opcode::Exit, 8, None, None),
            instruction_node(Opcode::Exit, 16, None, None),
        ];
        ast.set_text_size(24);
        ast.set_rodata_size(0);

        let result = build_program(ast, SbpfArch::V0, OptimizationConfig::enabled());

        assert!(result.is_ok());
        let program_layout = result.unwrap();
        assert!(!program_layout.code_section.get_nodes().iter().any(|node| {
            matches!(node, ASTNode::Label { label, .. }
                if label
                    .name
                    .starts_with("temp_"))
        }));
        let ASTNode::Instruction { instruction, .. } = &program_layout.code_section.get_nodes()[0]
        else {
            panic!("expected instruction");
        };
        assert_eq!(instruction.off, Some(Either::Right(1)));
    }

    #[test]
    fn test_build_program_simple() {
        for arch in [SbpfArch::V0, SbpfArch::V3] {
            let mut ast = AST::new();
            ast.nodes
                .push(instruction_node(Opcode::Exit, 0, None, None));
            ast.set_text_size(8);
            ast.set_rodata_size(0);

            let result = build_program(ast, arch, OptimizationConfig::default());
            assert!(result.is_ok());
            let parse_result = result.unwrap();
            assert!(parse_result.prog_is_static);
        }
    }

    #[test]
    fn test_build_program_undefined_label_error() {
        for arch in [SbpfArch::V0, SbpfArch::V3] {
            let mut ast = AST::new();
            ast.nodes.push(instruction_node(
                Opcode::Ja,
                0,
                Some(Either::Left("undefined_label".to_string())),
                None,
            ));
            ast.set_text_size(8);

            let result = build_program(ast, arch, OptimizationConfig::default());
            assert!(result.is_err());
        }
    }

    #[test]
    fn test_build_program_static_syscalls_no_relocation() {
        let mut ast = AST::new();

        ast.nodes.push(instruction_node(
            Opcode::Call,
            0,
            None,
            Some(Either::Left("sol_log_".to_string())),
        ));
        ast.nodes
            .push(instruction_node(Opcode::Exit, 8, None, None));

        ast.set_text_size(16);
        ast.set_rodata_size(0);

        let result = build_program(ast, SbpfArch::V3, OptimizationConfig::default());
        assert!(result.is_ok());
        let parse_result = result.unwrap();

        assert!(parse_result.prog_is_static);
        assert!(parse_result.relocation_data.get_rel_dyns().is_empty());
    }

    #[test]
    fn test_build_program_dynamic_syscalls_with_relocation() {
        let mut ast = AST::new();

        ast.nodes.push(instruction_node(
            Opcode::Call,
            0,
            None,
            Some(Either::Left("sol_log_".to_string())),
        ));
        ast.nodes
            .push(instruction_node(Opcode::Exit, 8, None, None));

        ast.set_text_size(16);
        ast.set_rodata_size(0);

        let result = build_program(ast, SbpfArch::V0, OptimizationConfig::default());
        assert!(result.is_ok());
        let parse_result = result.unwrap();

        assert!(!parse_result.prog_is_static);
        assert!(!parse_result.relocation_data.get_rel_dyns().is_empty());
    }

    #[test]
    fn test_build_program_rodata_data_relocation_v0() {
        let result = build_program(
            rodata_data_relocation_ast(),
            SbpfArch::V0,
            OptimizationConfig::default(),
        );
        assert!(result.is_ok());
        let layout = result.unwrap();
        assert!(!layout.prog_is_static);
        let target_address: u64 = 64 + 3 * 56 + 8 + 8;
        assert_eq!(
            &layout.data_section.bytecode()[..8],
            &(target_address << 32).to_le_bytes()
        );
    }

    #[test]
    fn test_build_program_rodata_data_relocation_v3() {
        let result = build_program(
            rodata_data_relocation_ast(),
            SbpfArch::V3,
            OptimizationConfig::default(),
        );
        assert!(result.is_ok());
        let layout = result.unwrap();
        assert!(layout.prog_is_static);
        assert_eq!(
            &layout.data_section.bytecode()[..8],
            &(ProgramHeader::V3_RODATA_VADDR + 8).to_le_bytes()
        );
    }

    #[test]
    fn test_build_program_rodata_alignment_v0() {
        let mut ast = rodata_data_relocation_ast();
        ast.set_rodata_alignment(64);
        let layout = build_program(ast, SbpfArch::V0, OptimizationConfig::default()).unwrap();
        // Rodata would start at 64 + 3 * 56 + 8 = 240, 16 zero bytes move it to 256.
        let bytes = layout.data_section.bytecode();
        assert_eq!(&bytes[..16], &[0; 16]);
        let target_address: u64 = 256 + 8;
        assert_eq!(&bytes[16..24], &(target_address << 32).to_le_bytes());
        assert_eq!(bytes.len(), 32);
    }

    #[test]
    fn test_v0_alignment_padding_preserves_function_relocation() {
        for optimization in [
            OptimizationConfig::disabled(),
            OptimizationConfig::enabled(),
        ] {
            let mut ast = rodata_fn_relocation_ast(".rodata.__v0_align");
            ast.set_rodata_alignment(64);
            let layout = build_program(ast, SbpfArch::V0, optimization).unwrap();

            let bytes = layout.data_section.bytecode();
            assert_eq!(&bytes[16..24], &(layout.text_vaddr() << 32).to_le_bytes());
        }
    }

    #[test]
    fn test_v0_alignment_padding_cannot_satisfy_an_undefined_label() {
        let mut ast = rodata_fn_relocation_ast("function");
        ast.set_rodata_alignment(64);
        ast.rodata_relocations[0].target = ".rodata.__v0_align".to_owned();

        let Err(errors) = build_program(ast, SbpfArch::V0, OptimizationConfig::disabled()) else {
            panic!("expected an undefined label");
        };
        assert!(errors.iter().any(|error| {
            matches!(
                error,
                CompileError::UndefinedLabel { label, .. } if label == ".rodata.__v0_align"
            )
        }));
    }

    #[test]
    fn test_build_program_rodata_alignment_v3() {
        let mut ast = rodata_data_relocation_ast();
        ast.set_rodata_alignment(64);
        let layout = build_program(ast, SbpfArch::V3, OptimizationConfig::default()).unwrap();
        let bytes = layout.data_section.bytecode();
        assert_eq!(
            &bytes[..8],
            &(ProgramHeader::V3_RODATA_VADDR + 8).to_le_bytes()
        );
        assert_eq!(bytes.len(), 16);
    }

    #[test]
    fn test_build_program_rodata_fn_relocation_v0() {
        let result = build_program(
            rodata_fn_relocation_ast("fn"),
            SbpfArch::V0,
            OptimizationConfig::default(),
        );
        assert!(result.is_ok());
        let layout = result.unwrap();
        assert!(!layout.prog_is_static);
        let target_address: u64 = 64 + 3 * 56;
        assert_eq!(
            &layout.data_section.bytecode()[..8],
            &(target_address << 32).to_le_bytes()
        );
    }

    #[test]
    fn test_build_program_rodata_fn_relocation_v3() {
        let result = build_program(
            rodata_fn_relocation_ast("fn"),
            SbpfArch::V3,
            OptimizationConfig::default(),
        );
        assert!(result.is_ok());
        let layout = result.unwrap();
        assert!(layout.prog_is_static);
        assert_eq!(
            &layout.data_section.bytecode()[..8],
            &ProgramHeader::V3_BYTECODE_VADDR.to_le_bytes()
        );
    }

    #[test]
    fn test_build_program_rodata_relocation_undefined_label() {
        let mut ast = AST::new();
        ast.nodes
            .push(instruction_node(Opcode::Exit, 0, None, None));
        ast.add_rodata_relocation(8, "invalid".to_string());
        ast.set_text_size(8);
        let result = build_program(ast, SbpfArch::V0, OptimizationConfig::default());
        let Err(errors) = result else {
            panic!("expected undefined label");
        };
        assert!(matches!(
            &errors[..],
            [CompileError::UndefinedLabel { label, .. }] if label == "invalid"
        ));
    }

    /// `entrypoint: <signed opcode> r0, <src register or imm>; exit`
    fn signed_div_program(opcode: Opcode, src_or_imm: Either<u8, i64>) -> AST {
        let mut ast = AST::new();
        ast.add_function_entry("entrypoint".to_string());
        ast.nodes = vec![
            label_node("entrypoint", 0),
            ASTNode::Instruction {
                instruction: Instruction {
                    opcode,
                    dst: Some(Register { n: 0 }),
                    src: src_or_imm.left().map(|n| Register { n }),
                    off: Some(Either::Right(sbpf_common::opcode::SIGNED_DIV_OFF)),
                    imm: src_or_imm.right().map(|v| Either::Right(Number::Int(v))),
                    span: 0..8,
                },
                offset: 0,
                origin: None,
            },
            instruction_node(Opcode::Exit, 8, None, None),
        ];
        ast.set_text_size(16);
        ast
    }

    fn assert_rejected_as_unexpanded(result: Result<ProgramLayout, Vec<CompileError>>) {
        let Err(errors) = result else {
            panic!("an unexpanded signed div must not build");
        };
        assert!(matches!(
            &errors[..],
            [CompileError::BytecodeError { custom_label: Some(label), .. }]
                if label == "Unexpanded signed division"
        ));
    }

    #[test]
    fn test_build_program_expands_signed_div() {
        let layout = build_program(
            signed_div_program(Opcode::Div64Reg, Either::Left(1)),
            SbpfArch::V3,
            OptimizationConfig::enabled(),
        )
        .unwrap();
        assert!(!layout.code_section.get_nodes().iter().any(|node| matches!(
            node,
            ASTNode::Instruction { instruction, .. } if instruction.is_signed_div_or_mod()
        )));
    }

    #[test]
    fn test_build_program_rejects_unexpanded_signed_div() {
        assert_rejected_as_unexpanded(build_program(
            signed_div_program(Opcode::Div64Reg, Either::Left(1)),
            SbpfArch::V3,
            OptimizationConfig::disabled(),
        ));
    }

    #[test]
    fn test_build_program_rejects_signed_div_without_expansion() {
        // The fixup has no expansion for 32-bit immediates, which LLVM never emits.
        assert_rejected_as_unexpanded(build_program(
            signed_div_program(Opcode::Div32Imm, Either::Right(-3)),
            SbpfArch::V3,
            OptimizationConfig::enabled(),
        ));
    }

    fn label_node(name: &str, offset: u64) -> ASTNode {
        ASTNode::Label {
            label: Label {
                name: name.to_string(),
                span: 0..0,
            },
            offset,
        }
    }

    fn instruction_node(
        opcode: Opcode,
        offset: u64,
        off: Option<Either<String, i16>>,
        imm: Option<Either<String, Number>>,
    ) -> ASTNode {
        ASTNode::Instruction {
            instruction: Instruction {
                opcode,
                dst: None,
                src: None,
                off,
                imm,
                span: 0..0,
            },
            offset,
            origin: None,
        }
    }

    fn internal_call_node(offset: u64, relative_offset: i64) -> ASTNode {
        ASTNode::Instruction {
            instruction: Instruction {
                opcode: Opcode::Call,
                dst: None,
                src: Some(Register { n: 1 }),
                off: None,
                imm: Some(Either::Right(Number::Int(relative_offset))),
                span: 0..0,
            },
            offset,
            origin: None,
        }
    }

    // Test AST with a rodata relocation targeting data in the rodata section.
    fn rodata_data_relocation_ast() -> AST {
        let mut ast = AST::new();
        ast.nodes
            .push(instruction_node(Opcode::Exit, 0, None, None));
        ast.rodata_nodes.push(ASTNode::ROData {
            rodata: ROData {
                name: "ptr".to_string(),
                args: vec![
                    Token::Directive("byte".to_string(), 0..1),
                    Token::VectorLiteral(vec![Number::Int(0); 8], 0..1),
                ],
                span: 0..1,
            },
            offset: 0,
        });
        ast.rodata_nodes.push(ASTNode::ROData {
            rodata: ROData {
                name: "data".to_string(),
                args: vec![
                    Token::Directive("byte".to_string(), 0..1),
                    Token::VectorLiteral(vec![Number::Int(0); 8], 0..1),
                ],
                span: 0..1,
            },
            offset: 8,
        });
        ast.add_rodata_relocation(0, "data".to_string());
        ast.set_text_size(8);
        ast.set_rodata_size(16);
        ast
    }

    // Test AST with a rodata relocation targeting a function in the text section.
    fn rodata_fn_relocation_ast(name: &str) -> AST {
        let mut ast = AST::new();
        ast.nodes.push(label_node(name, 0));
        ast.nodes
            .push(instruction_node(Opcode::Exit, 0, None, None));
        ast.rodata_nodes.push(ASTNode::ROData {
            rodata: ROData {
                name: "ptr".to_string(),
                args: vec![
                    Token::Directive("byte".to_string(), 0..1),
                    Token::VectorLiteral(vec![Number::Int(0); 8], 0..1),
                ],
                span: 0..1,
            },
            offset: 0,
        });
        ast.add_rodata_relocation(0, name.to_owned());
        ast.set_text_size(8);
        ast.set_rodata_size(8);
        ast
    }
}
