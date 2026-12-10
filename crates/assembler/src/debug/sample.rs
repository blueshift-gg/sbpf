//! A small program and its DWARF, shared by the debug info tests.

use {
    crate::{
        SbpfArch,
        ast::{AST, OptimizationConfig, build_program},
        astnode::{ASTNode, Label, ROData},
        optimizer::assign_offsets,
        parser::{ProgramLayout, Token},
        section::DebugSection,
    },
    either::Either,
    gimli::{
        DW_AT_location, DW_AT_low_pc, DW_AT_name, DW_AT_stmt_list, DW_TAG_lexical_block,
        DW_TAG_subprogram, DW_TAG_variable, Encoding, EndianSlice, Format, LineEncoding,
        LittleEndian, Register, SectionId, constants, read,
        write::{
            Address, AttributeValue, DwarfUnit, EndianVec, Expression, LineProgram, LineString,
            Location, LocationList, Range, RangeList, Sections,
        },
    },
    sbpf_common::{
        inst_param::{Number, Register as SbpfRegister},
        instruction::Instruction,
        opcode::Opcode,
    },
};

/// `.text` offsets of the functions before and after optimization.
pub const F: u64 = 0x00;
pub const G: u64 = 0x18;
pub const H: u64 = 0x28;
pub const INPUT_TEXT_SIZE: u64 = 0x30;
pub const H_OUT: u64 = 0x20;
pub const OUTPUT_TEXT_SIZE: u64 = 0x28;

/// `f` (`add32`, `lsh64`, `call h`; the `add32` gets a fix-up), `g`
/// (2 instructions, never called), `h` (`exit`), then 8 bytes of
/// rodata.
///
/// | function | before      | after                          |
/// |----------|-------------|--------------------------------|
/// | f        | 0x00..0x18  | 0x00..0x20 (fix-up at 0x08)    |
/// | g        | 0x18..0x28  | removed                        |
/// | h        | 0x28..0x30  | 0x20..0x28                     |
pub fn layout(arch: SbpfArch) -> ProgramLayout {
    let layout = build(arch, OptimizationConfig::enabled());
    assert_eq!(layout.code_section.get_size(), OUTPUT_TEXT_SIZE);
    layout
}

/// The same program built without optimization, so nothing moves.
pub fn unoptimized_layout(arch: SbpfArch) -> ProgramLayout {
    let layout = build(arch, OptimizationConfig::disabled());
    assert_eq!(layout.code_section.get_size(), INPUT_TEXT_SIZE);
    layout
}

fn build(arch: SbpfArch, optimization: OptimizationConfig) -> ProgramLayout {
    let label = |name: &str| ASTNode::Label {
        label: Label {
            name: name.to_string(),
            span: 0..0,
        },
        offset: 0,
    };
    let insn = |opcode, dst: Option<u8>, src: Option<u8>, imm| ASTNode::Instruction {
        instruction: Instruction {
            opcode,
            dst: dst.map(|n| SbpfRegister { n }),
            src: src.map(|n| SbpfRegister { n }),
            off: None,
            imm,
            span: 0..0,
        },
        offset: 0,
        origin: None,
    };
    let int = |value| Some(Either::Right(Number::Int(value)));
    let mut ast = AST::new();
    for name in ["f", "g", "h"] {
        ast.add_function_entry(name.to_string());
    }
    ast.nodes = vec![
        label("f"),
        insn(Opcode::Add32Reg, Some(1), Some(2), None),
        insn(Opcode::Lsh64Imm, Some(1), None, int(1)),
        insn(
            Opcode::Call,
            None,
            None,
            Some(Either::Left("h".to_string())),
        ),
        label("g"),
        insn(Opcode::Mov64Imm, Some(0), None, int(0)),
        insn(Opcode::Exit, None, None, None),
        label("h"),
        insn(Opcode::Exit, None, None, None),
    ];
    assign_offsets(&mut ast);
    ast.rodata_nodes.push(ASTNode::ROData {
        rodata: ROData {
            name: "data".to_string(),
            args: vec![
                Token::Directive("byte".to_string(), 0..0),
                Token::VectorLiteral(vec![Number::Int(0); 8], 0..0),
            ],
            span: 0..0,
        },
        offset: 0,
    });
    ast.set_rodata_size(8);
    let layout = build_program(ast, arch, optimization).unwrap();
    assert_eq!(layout.input_text_size, INPUT_TEXT_SIZE);
    layout
}

/// DWARF for [`layout`] as the linker hands it over: a unit with
/// `f`, `g`, `h`, a lexical block in `f` whose ranges cover part of `f`
/// and all of `g`, a local in `f` with a location list over the same
/// ranges, a local in `g`, and a static in `.rodata`.
pub fn input_dwarf(version: u16, layout: &ProgramLayout) -> Vec<DebugSection> {
    let text = layout.text_vaddr();
    let at = |offset: u64| Address::Constant(text + offset);
    let encoding = Encoding {
        format: Format::Dwarf32,
        version,
        address_size: 8,
    };
    let mut dwarf = DwarfUnit::new(encoding);

    let mut program = LineProgram::new(
        encoding,
        LineEncoding::default(),
        LineString::String(b"/src".to_vec()),
        None,
        LineString::String(b"lib.rs".to_vec()),
        None,
    );
    let dir = program.default_directory();
    let file = program.add_file(LineString::String(b"lib.rs".to_vec()), dir, None);
    program.begin_sequence(Some(at(F)));
    for (offset, line) in [(F, 1), (0x08, 2), (0x10, 3), (G, 10), (H, 20)] {
        program.row().address_offset = offset;
        program.row().file = file;
        program.row().line = line;
        program.generate_row();
    }
    program.end_sequence(INPUT_TEXT_SIZE);
    dwarf.unit.line_program = program;

    let root = dwarf.unit.root();
    let unit = &mut dwarf.unit;
    unit.get_mut(root)
        .set(DW_AT_name, AttributeValue::String(b"lib.rs".to_vec()));
    unit.get_mut(root)
        .set(DW_AT_stmt_list, AttributeValue::LineProgramRef);
    unit.get_mut(root)
        .set(DW_AT_low_pc, AttributeValue::Address(at(F)));
    unit.get_mut(root).set(
        constants::DW_AT_high_pc,
        AttributeValue::Udata(INPUT_TEXT_SIZE),
    );

    let mut add = |parent, tag, name: &str| {
        let id = unit.add(parent, tag);
        unit.get_mut(id)
            .set(DW_AT_name, AttributeValue::String(name.as_bytes().to_vec()));
        id
    };
    let functions = [("f", F, G), ("g", G, H), ("h", H, INPUT_TEXT_SIZE)]
        .map(|(name, start, end)| (add(root, DW_TAG_subprogram, name), start, end));
    let [(f, ..), (g, ..), _] = functions;
    let block = add(f, DW_TAG_lexical_block, "block");
    let local = add(f, DW_TAG_variable, "local");
    add(g, DW_TAG_variable, "removed_local");
    let data = add(root, DW_TAG_variable, "DATA");

    for (id, start, end) in functions {
        unit.get_mut(id)
            .set(DW_AT_low_pc, AttributeValue::Address(at(start)));
        unit.get_mut(id)
            .set(constants::DW_AT_high_pc, AttributeValue::Udata(end - start));
    }
    let base = Address::Constant(0);
    let ranges = unit.ranges.add(RangeList(vec![
        Range::BaseAddress { address: base },
        Range::StartEnd {
            begin: at(0x08),
            end: at(0x10),
        },
        Range::StartEnd {
            begin: at(G),
            end: at(H),
        },
    ]));
    unit.get_mut(block).set(
        constants::DW_AT_ranges,
        AttributeValue::RangeListRef(ranges),
    );
    let register = |n| {
        let mut expression = Expression::new();
        expression.op_reg(Register(n));
        expression
    };
    let locations = unit.locations.add(LocationList(vec![
        Location::BaseAddress { address: base },
        Location::StartEnd {
            begin: at(0x08),
            end: at(0x10),
            data: register(1),
        },
        Location::StartEnd {
            begin: at(G),
            end: at(H),
            data: register(2),
        },
    ]));
    unit.get_mut(local)
        .set(DW_AT_location, AttributeValue::LocationListRef(locations));
    let mut address = Expression::new();
    address.op_addr(Address::Constant(layout.input_rodata_vaddr() + 4));
    unit.get_mut(data)
        .set(DW_AT_location, AttributeValue::Exprloc(address));

    let mut sections = Sections::new(EndianVec::new(LittleEndian));
    dwarf.write(&mut sections).unwrap();
    let mut result = Vec::new();
    sections
        .for_each(|id, data| {
            result.push(DebugSection::new(id.name(), 0, data.slice().to_vec()));
            Ok::<_, ()>(())
        })
        .unwrap();
    result
}

/// What a profiler or debugger reads back from relinked DWARF.
#[derive(Debug, Default, PartialEq)]
pub struct Summary {
    /// Name and address ranges of every DIE with addresses.
    pub ranges: Vec<(String, Vec<std::ops::Range<u64>>)>,
    /// Name of every other DIE.
    pub names: Vec<String>,
    /// Address and line of each row, `None` marking a sequence end.
    pub rows: Vec<(u64, Option<u64>)>,
    pub locations: Vec<(u64, u64)>,
    pub addresses: Vec<u64>,
}

pub fn summarize(sections: &[DebugSection]) -> Summary {
    let load = |id: SectionId| -> read::Result<EndianSlice<'_, LittleEndian>> {
        let data = sections
            .iter()
            .find(|section| section.name() == id.name())
            .map_or(&[][..], DebugSection::data);
        Ok(EndianSlice::new(data, LittleEndian))
    };
    let dwarf = read::Dwarf::load(load).unwrap();
    let mut summary = Summary::default();
    let mut units = dwarf.units();
    while let Some(header) = units.next().unwrap() {
        let unit = dwarf.unit(header).unwrap();
        let unit = unit.unit_ref(&dwarf);
        let mut rows = unit.line_program.clone().unwrap().rows();
        while let Some((_, row)) = rows.next_row().unwrap() {
            let line = (!row.end_sequence()).then(|| row.line().unwrap().get());
            summary.rows.push((row.address(), line));
        }
        let mut entries = unit.entries();
        while let Some(entry) = entries.next_dfs().unwrap() {
            let name = entry.attr_value(DW_AT_name).map_or(String::new(), |name| {
                unit.attr_string(name)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            });
            let ranges: Vec<_> = {
                let mut ranges = unit.die_ranges(entry).unwrap();
                std::iter::from_fn(|| ranges.next().unwrap())
                    .map(|range| range.begin..range.end)
                    .collect()
            };
            if ranges.is_empty() {
                summary.names.push(name);
            } else {
                summary.ranges.push((name, ranges));
            }
            match entry.attr_value(DW_AT_location) {
                Some(read::AttributeValue::Exprloc(expression)) => {
                    let mut operations = expression.operations(unit.encoding());
                    if let Some(read::Operation::Address { address }) = operations.next().unwrap() {
                        summary.addresses.push(address);
                    }
                }
                Some(read::AttributeValue::LocationListsRef(offset)) => {
                    let mut locations = unit.locations(offset).unwrap();
                    while let Some(location) = locations.next().unwrap() {
                        summary
                            .locations
                            .push((location.range.begin, location.range.end));
                    }
                }
                _ => {}
            }
        }
    }
    summary
}
