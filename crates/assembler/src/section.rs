use crate::{
    SbpfArch,
    astnode::{ASTNode, ROData},
    dynsym::{DynamicSymbol, RelDyn},
    header::SectionHeader,
    parser::Token,
};

// Base Section trait
pub trait Section {
    fn name(&self) -> &str {
        ".unknown" // Default section name
    }

    fn bytecode(&self) -> Vec<u8> {
        Vec::new() // Default empty bytecode
    }

    // fn get_size(&self) -> u64
    fn size(&self) -> u64 {
        self.bytecode().len() as u64
    }

    // fn get_aligned_size(&self) -> u64

    // fn section_header_bytecode(&self) -> Vec<u8>
}

// Code Section implementation
#[derive(Debug)]
pub struct CodeSection {
    name: String,
    nodes: Vec<ASTNode>,
    size: u64,
    offset: u64,
    vaddr: u64,
    arch: SbpfArch,
}

impl CodeSection {
    pub fn new(nodes: Vec<ASTNode>, size: u64) -> Self {
        Self {
            name: String::from(".text"),
            nodes,
            size,
            offset: 0,
            vaddr: 0,
            arch: SbpfArch::default(),
        }
    }

    pub fn with_arch(mut self, arch: SbpfArch) -> Self {
        self.arch = arch;
        self
    }

    pub fn get_nodes(&self) -> &Vec<ASTNode> {
        &self.nodes
    }

    pub fn get_size(&self) -> u64 {
        self.size
    }

    pub fn set_offset(&mut self, offset: u64) {
        self.offset = offset;
        self.vaddr = offset;
    }

    pub fn set_vaddr(&mut self, vaddr: u64) {
        self.vaddr = vaddr;
    }

    pub fn section_header_bytecode(&self) -> Vec<u8> {
        let flags = SectionHeader::SHF_ALLOC | SectionHeader::SHF_EXECINSTR;
        SectionHeader::new(
            1,
            SectionHeader::SHT_PROGBITS,
            flags,
            self.vaddr,
            self.offset,
            self.size,
            0,
            0,
            4,
            0,
        )
        .bytecode()
    }
}

impl Section for CodeSection {
    fn name(&self) -> &str {
        &self.name
    }

    fn bytecode(&self) -> Vec<u8> {
        let mut bytecode = Vec::new();
        for node in &self.nodes {
            let node_bytes = match node {
                ASTNode::Instruction { instruction, .. } if self.arch.is_v3() => {
                    Some(instruction.to_bytes_sbpf_v3().unwrap())
                }
                _ => node.bytecode(),
            };
            if let Some(node_bytes) = node_bytes {
                bytecode.extend(node_bytes);
            }
        }
        bytecode
    }

    fn size(&self) -> u64 {
        self.size
    }
}

// Data Section implementation
#[derive(Debug)]
pub struct DataSection {
    name: String,
    nodes: Vec<ASTNode>,
    size: u64,
    pub(crate) alignment_padding: u64,
    offset: u64,
    vaddr: u64,
}

impl DataSection {
    pub fn new(nodes: Vec<ASTNode>, size: u64) -> Self {
        Self {
            name: String::from(".rodata"),
            nodes,
            size,
            alignment_padding: 0,
            offset: 0,
            vaddr: 0,
        }
    }

    pub fn get_nodes(&self) -> &Vec<ASTNode> {
        &self.nodes
    }

    pub fn get_size(&self) -> u64 {
        self.size
    }

    pub fn set_offset(&mut self, offset: u64) {
        self.offset = offset;
        self.vaddr = offset;
    }

    pub fn set_vaddr(&mut self, vaddr: u64) {
        self.vaddr = vaddr;
    }

    pub fn rodata(&self) -> Vec<(String, usize, String)> {
        let mut ro_data_labels = Vec::new();
        for node in &self.nodes {
            if let ASTNode::ROData {
                rodata: ROData { name, args, .. },
                offset,
            } = node
                && let Some(Token::StringLiteral(str_literal, _)) = args.get(1)
            {
                ro_data_labels.push((name.clone(), *offset as usize, str_literal.clone()));
            }
        }
        ro_data_labels
    }

    pub fn section_header_bytecode(&self) -> Vec<u8> {
        let flags = SectionHeader::SHF_ALLOC; // Read-only data
        SectionHeader::new(
            7,
            SectionHeader::SHT_PROGBITS,
            flags,
            self.vaddr,
            self.offset,
            self.size,
            0,
            0,
            1,
            0,
        )
        .bytecode()
    }
}

impl Section for DataSection {
    fn name(&self) -> &str {
        &self.name
    }

    fn size(&self) -> u64 {
        // Return 8-byte aligned size
        (self.size + 7) & !7
    }

    fn bytecode(&self) -> Vec<u8> {
        let mut bytecode = Vec::new();
        for node in &self.nodes {
            if let Some(node_bytes) = node.bytecode() {
                bytecode.extend(node_bytes);
            }
        }
        // Add padding to make size multiple of 8
        while bytecode.len() % 8 != 0 {
            bytecode.push(0);
        }

        bytecode
    }
}

#[derive(Debug, Default)]
pub struct NullSection {
    name: String,
    offset: u64,
}

impl NullSection {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn section_header_bytecode(&self) -> Vec<u8> {
        SectionHeader::new(0, SectionHeader::SHT_NULL, 0, 0, 0, 0, 0, 0, 0, 0).bytecode()
    }
}

impl Section for NullSection {
    // We can use all default implementations from the Section trait
}

#[derive(Debug)]
pub struct ShStrTabSection {
    name: String,
    name_offset: u32,
    section_names: Vec<String>,
    offset: u64,
}

impl ShStrTabSection {
    pub fn new(name_offset: u32, section_names: Vec<String>) -> Self {
        Self {
            name: String::from(".s"),
            name_offset,
            section_names: {
                let mut names = section_names;
                names.push(".s".to_string());
                names
            },
            offset: 0,
        }
    }

    pub fn set_offset(&mut self, offset: u64) {
        self.offset = offset;
    }

    pub fn section_header_bytecode(&self) -> Vec<u8> {
        SectionHeader::new(
            self.name_offset,
            SectionHeader::SHT_STRTAB,
            0,
            0,
            self.offset,
            self.size(),
            0,
            0,
            1,
            0,
        )
        .bytecode()
    }
}

impl Section for ShStrTabSection {
    fn name(&self) -> &str {
        &self.name
    }

    fn bytecode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        // First byte is null
        bytes.push(0);

        // Add each non-empty section name with null terminator
        for name in &self.section_names {
            if !name.is_empty() {
                bytes.extend(name.as_bytes());
                bytes.push(0); // null terminator
            }
        }

        // Add padding to make size multiple of 8
        while bytes.len() % 8 != 0 {
            bytes.push(0);
        }

        bytes
    }

    fn size(&self) -> u64 {
        // Calculate section header offset
        let mut section_name_size = 0;

        for name in &self.section_names {
            if !name.is_empty() {
                section_name_size += 1 + name.len();
            }
        }

        section_name_size += 1; // null section

        section_name_size as u64 // Return the calculated size
    }
}

#[derive(Debug)]
pub struct DynamicSection {
    name: String,
    name_offset: u32,
    offset: u64,
    link: u32,
    rel_offset: u64,
    rel_size: u64,
    rel_count: u64,
    dynsym_offset: u64,
    dynstr_offset: u64,
    dynstr_size: u64,
}

impl DynamicSection {
    pub fn new(name_offset: u32) -> Self {
        Self {
            name: String::from(".dynamic"),
            name_offset,
            offset: 0,
            link: 0,
            rel_offset: 0,
            rel_size: 0,
            rel_count: 0,
            dynsym_offset: 0,
            dynstr_offset: 0,
            dynstr_size: 0,
        }
    }

    pub fn set_offset(&mut self, offset: u64) {
        self.offset = offset;
    }

    pub fn set_link(&mut self, link: u32) {
        self.link = link;
    }

    pub fn set_rel_offset(&mut self, offset: u64) {
        self.rel_offset = offset;
    }

    pub fn set_rel_size(&mut self, size: u64) {
        self.rel_size = size;
    }

    pub fn set_rel_count(&mut self, count: u64) {
        self.rel_count = count;
    }

    pub fn set_dynsym_offset(&mut self, offset: u64) {
        self.dynsym_offset = offset;
    }

    pub fn set_dynstr_offset(&mut self, offset: u64) {
        self.dynstr_offset = offset;
    }

    pub fn set_dynstr_size(&mut self, size: u64) {
        self.dynstr_size = size;
    }

    pub fn section_header_bytecode(&self) -> Vec<u8> {
        SectionHeader::new(
            self.name_offset,
            SectionHeader::SHT_DYNAMIC,
            SectionHeader::SHF_ALLOC | SectionHeader::SHF_WRITE,
            self.offset,
            self.offset,
            self.size(),
            self.link,
            0,
            8,
            16,
        )
        .bytecode()
    }
}

impl Section for DynamicSection {
    fn name(&self) -> &str {
        &self.name
    }

    fn bytecode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();

        // DT_FLAGS (DF_TEXTREL)
        bytes.extend_from_slice(&0x1e_u64.to_le_bytes());
        bytes.extend_from_slice(&0x04_u64.to_le_bytes());

        // DT_REL
        bytes.extend_from_slice(&0x11_u64.to_le_bytes());
        bytes.extend_from_slice(&self.rel_offset.to_le_bytes());

        // DT_RELSZ
        bytes.extend_from_slice(&0x12_u64.to_le_bytes());
        bytes.extend_from_slice(&self.rel_size.to_le_bytes());

        // DT_RELENT
        bytes.extend_from_slice(&0x13_u64.to_le_bytes());
        bytes.extend_from_slice(&0x10_u64.to_le_bytes()); // Constant: 16 bytes per entry

        // DT_RELCOUNT: number of relative relocation entries
        if self.rel_count > 0 {
            bytes.extend_from_slice(&0x6fff_fffa_u64.to_le_bytes());
            bytes.extend_from_slice(&self.rel_count.to_le_bytes());
        }

        // DT_SYMTAB
        bytes.extend_from_slice(&0x06_u64.to_le_bytes());
        bytes.extend_from_slice(&self.dynsym_offset.to_le_bytes());

        // DT_SYMENT
        bytes.extend_from_slice(&0x0b_u64.to_le_bytes());
        bytes.extend_from_slice(&0x18_u64.to_le_bytes()); // Constant: 24 bytes per symbol

        // DT_STRTAB
        bytes.extend_from_slice(&0x05_u64.to_le_bytes());
        bytes.extend_from_slice(&self.dynstr_offset.to_le_bytes());

        // DT_STRSZ
        bytes.extend_from_slice(&0x0a_u64.to_le_bytes());
        bytes.extend_from_slice(&self.dynstr_size.to_le_bytes());

        // DT_TEXTREL
        bytes.extend_from_slice(&0x16_u64.to_le_bytes());
        bytes.extend_from_slice(&0x00_u64.to_le_bytes());

        // DT_NULL
        bytes.extend_from_slice(&0x00_u64.to_le_bytes());
        bytes.extend_from_slice(&0x00_u64.to_le_bytes());

        bytes
    }

    fn size(&self) -> u64 {
        if self.rel_count > 0 { 11 * 16 } else { 10 * 16 }
    }
}

#[derive(Debug)]
pub struct DynStrSection {
    name: String,
    name_offset: u32,
    symbol_names: Vec<String>,
    offset: u64,
}

impl DynStrSection {
    pub fn new(name_offset: u32, symbol_names: Vec<String>) -> Self {
        Self {
            name: String::from(".dynstr"),
            name_offset,
            symbol_names,
            offset: 0,
        }
    }

    pub fn set_offset(&mut self, offset: u64) {
        self.offset = offset;
    }

    pub fn section_header_bytecode(&self) -> Vec<u8> {
        SectionHeader::new(
            self.name_offset,
            SectionHeader::SHT_STRTAB,
            SectionHeader::SHF_ALLOC, // Allocatable section
            self.offset,
            self.offset,
            self.size(),
            0,
            0,
            1,
            0,
        )
        .bytecode()
    }
}

impl Section for DynStrSection {
    fn name(&self) -> &str {
        &self.name
    }

    fn bytecode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        // First byte is null
        bytes.push(0);

        // Add each symbol name with null terminator
        for name in &self.symbol_names {
            bytes.extend(name.as_bytes());
            bytes.push(0); // null terminator
        }
        // add padding to make size multiple of 8
        while bytes.len() % 8 != 0 {
            bytes.push(0);
        }
        bytes
    }

    fn size(&self) -> u64 {
        // Calculate total size: initial null byte + sum of (name lengths + null terminators)
        let mut size = 1 + self
            .symbol_names
            .iter()
            .map(|name| name.len() + 1)
            .sum::<usize>();
        // add padding to make size multiple of 8
        while size % 8 != 0 {
            size += 1;
        }
        size as u64
    }
}

#[derive(Debug)]
pub struct DynSymSection {
    name: String,
    name_offset: u32,
    offset: u64,
    link: u32,
    symbols: Vec<DynamicSymbol>,
}

impl DynSymSection {
    pub fn new(name_offset: u32, symbols: Vec<DynamicSymbol>) -> Self {
        Self {
            name: String::from(".dynsym"),
            name_offset,
            offset: 0,
            link: 0,
            symbols,
        }
    }

    pub fn set_offset(&mut self, offset: u64) {
        self.offset = offset;
    }

    pub fn set_link(&mut self, link: u32) {
        self.link = link;
    }

    pub fn section_header_bytecode(&self) -> Vec<u8> {
        let flags = SectionHeader::SHF_ALLOC;
        SectionHeader::new(
            self.name_offset,
            SectionHeader::SHT_DYNSYM,
            flags,
            self.offset,
            self.offset,
            self.size(),
            self.link,
            1,
            8,
            24,
        )
        .bytecode()
    }
}

impl Section for DynSymSection {
    fn name(&self) -> &str {
        &self.name
    }

    fn size(&self) -> u64 {
        // Each symbol entry is 24 bytes
        (self.symbols.len() as u64) * 24
    }

    fn bytecode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for symbol in &self.symbols {
            bytes.extend(symbol.bytecode());
        }
        bytes
    }
}

#[derive(Debug)]
pub struct RelDynSection {
    name: String,
    name_offset: u32,
    offset: u64,
    link: u32,
    entries: Vec<RelDyn>,
}

impl RelDynSection {
    pub fn new(name_offset: u32, entries: Vec<RelDyn>) -> Self {
        Self {
            name: String::from(".rel.dyn"),
            name_offset,
            offset: 0,
            link: 0,
            entries,
        }
    }

    pub fn set_offset(&mut self, offset: u64) {
        self.offset = offset;
    }

    pub fn set_link(&mut self, link: u32) {
        self.link = link;
    }

    pub fn size(&self) -> u64 {
        (self.entries.len() * 16) as u64 // Each RelDyn entry is 16 bytes
    }

    pub fn section_header_bytecode(&self) -> Vec<u8> {
        let flags = SectionHeader::SHF_ALLOC;
        SectionHeader::new(
            self.name_offset,
            SectionHeader::SHT_REL,
            flags,
            self.offset,
            self.offset,
            self.size(),
            self.link,
            0,
            8,
            16,
        )
        .bytecode()
    }
}

impl Section for RelDynSection {
    fn name(&self) -> &str {
        &self.name
    }

    fn size(&self) -> u64 {
        self.size()
    }

    fn bytecode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for entry in &self.entries {
            bytes.extend(entry.bytecode());
        }
        bytes
    }
}
#[derive(Debug, Clone)]
pub struct DebugSection {
    name: String,
    name_offset: u32,
    data: Vec<u8>,
    offset: u64,
}

impl DebugSection {
    pub fn new(name: &str, name_offset: u32, data: Vec<u8>) -> Self {
        Self {
            name: name.to_string(),
            name_offset,
            data,
            offset: 0,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn size(&self) -> u64 {
        let raw = self.data.len();
        let padding = (8 - (raw % 8)) % 8;
        (raw + padding) as u64
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn bytecode(&self) -> Vec<u8> {
        let mut bytes = self.data.clone();
        while !bytes.len().is_multiple_of(8) {
            bytes.push(0);
        }
        bytes
    }

    pub fn set_offset(&mut self, offset: u64) {
        self.offset = offset;
    }

    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn set_name_offset(&mut self, name_offset: u32) {
        self.name_offset = name_offset;
    }

    pub fn name_offset(&self) -> u32 {
        self.name_offset
    }

    pub fn section_header_bytecode(&self) -> Vec<u8> {
        SectionHeader::new(
            self.name_offset,
            SectionHeader::SHT_PROGBITS,
            0,
            0,
            self.offset,
            self.data.len() as u64, // size without padding
            0,
            0,
            1,
            0,
        )
        .bytecode()
    }
}

/// A `.symtab` entry for a label in `.text`.
#[derive(Debug, Clone, PartialEq)]
pub struct TextSymbol {
    pub name: String,
    /// `STT_FUNC` if true, otherwise `STT_NOTYPE`.
    pub is_function: bool,
    /// `STB_GLOBAL` if true, otherwise `STB_LOCAL`.
    pub is_global: bool,
    /// Virtual address.
    pub value: u64,
    pub size: u64,
}

/// `.symtab`: names for the functions and labels in `.text`, for debuggers
/// and profilers. It is not loaded. Its names are in a [`StrTabSection`].
#[derive(Debug)]
pub struct SymTabSection {
    name: String,
    name_offset: u32,
    offset: u64,
    /// Section header indices of `.strtab` and `.text`, set by
    /// [`Self::set_indices`] once the section order is known.
    strtab_index: u32,
    text_index: u16,
    /// `(st_name, st_info, st_value, st_size)`, locals first, then globals.
    entries: Vec<(u32, u8, u64, u64)>,
    local_count: u32,
}

impl SymTabSection {
    const ENTRY_SIZE: u64 = 24;
    const STB_LOCAL: u8 = 0;
    const STB_GLOBAL: u8 = 1;
    const STT_NOTYPE: u8 = 0;
    const STT_FUNC: u8 = 2;

    /// Builds `.symtab` and the `.strtab` holding its names.
    pub fn new(mut symbols: Vec<TextSymbol>) -> (Self, StrTabSection) {
        // ELF requires local symbols before global ones.
        symbols.sort_by_key(|symbol| symbol.is_global);
        let mut names = vec![0u8];
        // Index 0 is the reserved null symbol.
        let mut entries = vec![(0, 0, 0, 0)];
        for symbol in &symbols {
            let name = names.len() as u32;
            names.extend(symbol.name.as_bytes());
            names.push(0);
            let binding = if symbol.is_global {
                Self::STB_GLOBAL
            } else {
                Self::STB_LOCAL
            };
            let kind = if symbol.is_function {
                Self::STT_FUNC
            } else {
                Self::STT_NOTYPE
            };
            entries.push((name, binding << 4 | kind, symbol.value, symbol.size));
        }
        let local_count = 1 + symbols.iter().filter(|symbol| !symbol.is_global).count() as u32;
        let symtab = Self {
            name: String::from(".symtab"),
            name_offset: 0,
            offset: 0,
            strtab_index: 0,
            text_index: 0,
            entries,
            local_count,
        };
        (symtab, StrTabSection::new(".strtab", names))
    }

    pub fn set_name_offset(&mut self, name_offset: u32) {
        self.name_offset = name_offset;
    }

    pub fn set_offset(&mut self, offset: u64) {
        self.offset = offset;
    }

    pub fn set_indices(&mut self, strtab_index: u32, text_index: u16) {
        self.strtab_index = strtab_index;
        self.text_index = text_index;
    }

    pub fn section_header_bytecode(&self) -> Vec<u8> {
        SectionHeader::new(
            self.name_offset,
            SectionHeader::SHT_SYMTAB,
            0,
            0,
            self.offset,
            self.size(),
            self.strtab_index,
            self.local_count,
            8,
            Self::ENTRY_SIZE,
        )
        .bytecode()
    }
}

impl Section for SymTabSection {
    fn name(&self) -> &str {
        &self.name
    }

    fn size(&self) -> u64 {
        self.entries.len() as u64 * Self::ENTRY_SIZE
    }

    fn bytecode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for (index, &(name, info, value, size)) in self.entries.iter().enumerate() {
            let section_index = if index == 0 { 0 } else { self.text_index };
            bytes.extend(DynamicSymbol::new(name, info, 0, section_index, value, size).bytecode());
        }
        bytes
    }
}

/// A string table that is not loaded, such as `.strtab`.
#[derive(Debug)]
pub struct StrTabSection {
    name: String,
    name_offset: u32,
    offset: u64,
    data: Vec<u8>,
}

impl StrTabSection {
    fn new(name: &str, data: Vec<u8>) -> Self {
        Self {
            name: name.to_string(),
            name_offset: 0,
            offset: 0,
            data,
        }
    }

    pub fn set_name_offset(&mut self, name_offset: u32) {
        self.name_offset = name_offset;
    }

    pub fn set_offset(&mut self, offset: u64) {
        self.offset = offset;
    }

    pub fn section_header_bytecode(&self) -> Vec<u8> {
        SectionHeader::new(
            self.name_offset,
            SectionHeader::SHT_STRTAB,
            0,
            0,
            self.offset,
            self.data.len() as u64,
            0,
            0,
            1,
            0,
        )
        .bytecode()
    }
}

impl Section for StrTabSection {
    fn name(&self) -> &str {
        &self.name
    }

    /// Padded to 8 bytes so the next section stays aligned.
    fn size(&self) -> u64 {
        (self.data.len() as u64).next_multiple_of(8)
    }

    fn bytecode(&self) -> Vec<u8> {
        let mut bytes = self.data.clone();
        bytes.resize(self.size() as usize, 0);
        bytes
    }
}

#[derive(Debug)]
pub enum SectionType {
    Code(CodeSection),
    Data(DataSection),
    ShStrTab(ShStrTabSection),
    Dynamic(DynamicSection),
    DynStr(DynStrSection),
    DynSym(DynSymSection),
    Default(NullSection),
    RelDyn(RelDynSection),
    Debug(DebugSection),
    SymTab(SymTabSection),
    StrTab(StrTabSection),
}

impl SectionType {
    pub fn name(&self) -> &str {
        match self {
            SectionType::Code(cs) => &cs.name,
            SectionType::Data(ds) => &ds.name,
            SectionType::ShStrTab(ss) => &ss.name,
            SectionType::Dynamic(ds) => &ds.name,
            SectionType::DynStr(ds) => &ds.name,
            SectionType::DynSym(ds) => &ds.name,
            SectionType::Default(ds) => &ds.name,
            SectionType::RelDyn(ds) => &ds.name,
            SectionType::Debug(ds) => ds.name(),
            SectionType::SymTab(ss) => ss.name(),
            SectionType::StrTab(ss) => ss.name(),
        }
    }

    pub fn bytecode(&self) -> Vec<u8> {
        match self {
            SectionType::Code(cs) => cs.bytecode(),
            SectionType::Data(ds) => ds.bytecode(),
            SectionType::ShStrTab(ss) => ss.bytecode(),
            SectionType::Dynamic(ds) => ds.bytecode(),
            SectionType::DynStr(ds) => ds.bytecode(),
            SectionType::DynSym(ds) => ds.bytecode(),
            SectionType::Default(ds) => ds.bytecode(),
            SectionType::RelDyn(ds) => ds.bytecode(),
            SectionType::Debug(ds) => ds.bytecode(),
            SectionType::SymTab(ss) => ss.bytecode(),
            SectionType::StrTab(ss) => ss.bytecode(),
        }
    }

    pub fn size(&self) -> u64 {
        match self {
            SectionType::Code(cs) => cs.size(),
            SectionType::Data(ds) => ds.size(),
            SectionType::ShStrTab(ss) => ss.size(),
            SectionType::Dynamic(ds) => ds.size(),
            SectionType::DynStr(ds) => ds.size(),
            SectionType::DynSym(ds) => ds.size(),
            SectionType::Default(ds) => ds.size(),
            SectionType::RelDyn(ds) => ds.size(),
            SectionType::Debug(ds) => ds.size(),
            SectionType::SymTab(ss) => ss.size(),
            SectionType::StrTab(ss) => ss.size(),
        }
    }

    pub fn section_header_bytecode(&self) -> Vec<u8> {
        match self {
            SectionType::Code(cs) => cs.section_header_bytecode(),
            SectionType::Data(ds) => ds.section_header_bytecode(),
            SectionType::ShStrTab(ss) => ss.section_header_bytecode(),
            SectionType::Dynamic(ds) => ds.section_header_bytecode(),
            SectionType::DynStr(ds) => ds.section_header_bytecode(),
            SectionType::DynSym(ds) => ds.section_header_bytecode(),
            SectionType::Default(ds) => ds.section_header_bytecode(),
            SectionType::RelDyn(ds) => ds.section_header_bytecode(),
            SectionType::Debug(ds) => ds.section_header_bytecode(),
            SectionType::SymTab(ss) => ss.section_header_bytecode(),
            SectionType::StrTab(ss) => ss.section_header_bytecode(),
        }
    }

    pub fn set_offset(&mut self, offset: u64) {
        match self {
            SectionType::Code(cs) => cs.set_offset(offset),
            SectionType::Data(ds) => ds.set_offset(offset),
            SectionType::ShStrTab(ss) => ss.set_offset(offset),
            SectionType::Dynamic(ds) => ds.set_offset(offset),
            SectionType::DynStr(ds) => ds.set_offset(offset),
            SectionType::DynSym(ds) => ds.set_offset(offset),
            SectionType::RelDyn(ds) => ds.set_offset(offset),
            SectionType::Default(_) => (), // NullSection doesn't need offset
            SectionType::Debug(ds) => ds.set_offset(offset),
            SectionType::SymTab(ss) => ss.set_offset(offset),
            SectionType::StrTab(ss) => ss.set_offset(offset),
        }
    }

    pub fn set_vaddr(&mut self, vaddr: u64) {
        match self {
            SectionType::Code(cs) => cs.set_vaddr(vaddr),
            SectionType::Data(ds) => ds.set_vaddr(vaddr),
            _ => (),
        }
    }

    pub fn offset(&self) -> u64 {
        match self {
            SectionType::Code(cs) => cs.offset,
            SectionType::Data(ds) => ds.offset,
            SectionType::ShStrTab(ss) => ss.offset,
            SectionType::Dynamic(ds) => ds.offset,
            SectionType::DynStr(ds) => ds.offset,
            SectionType::DynSym(ds) => ds.offset,
            SectionType::Default(ns) => ns.offset,
            SectionType::RelDyn(rs) => rs.offset,
            SectionType::Debug(ds) => ds.offset(),
            SectionType::SymTab(ss) => ss.offset,
            SectionType::StrTab(ss) => ss.offset,
        }
    }
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        sbpf_common::{instruction::Instruction, opcode::Opcode},
    };

    #[test]
    fn test_code_section_new() {
        let inst = Instruction {
            opcode: Opcode::Exit,
            dst: None,
            src: None,
            off: None,
            imm: None,
            span: 0..4,
        };
        let nodes = vec![ASTNode::Instruction {
            instruction: inst,
            offset: 0,
            origin: None,
        }];

        let section = CodeSection::new(nodes, 8);
        assert_eq!(section.name(), ".text");
        assert_eq!(section.get_size(), 8);
    }

    #[test]
    fn test_code_section_bytecode() {
        let inst = Instruction {
            opcode: Opcode::Exit,
            dst: None,
            src: None,
            off: None,
            imm: None,
            span: 0..4,
        };
        let nodes = vec![ASTNode::Instruction {
            instruction: inst,
            offset: 0,
            origin: None,
        }];

        let section = CodeSection::new(nodes, 8);
        let bytes = section.bytecode();
        assert_eq!(bytes.len(), 8);
    }

    #[test]
    fn test_data_section_new() {
        let rodata = ROData {
            name: "msg".to_string(),
            args: vec![
                Token::Directive("ascii".to_string(), 0..5),
                Token::StringLiteral("Hi".to_string(), 6..10),
            ],
            span: 0..10,
        };
        let nodes = vec![ASTNode::ROData { rodata, offset: 0 }];

        let section = DataSection::new(nodes, 2);
        assert_eq!(section.name(), ".rodata");
        assert_eq!(section.get_size(), 2);
    }

    #[test]
    fn test_data_section_rodata() {
        let rodata = ROData {
            name: "my_str".to_string(),
            args: vec![
                Token::Directive("ascii".to_string(), 0..5),
                Token::StringLiteral("test".to_string(), 6..12),
            ],
            span: 0..12,
        };
        let nodes = vec![ASTNode::ROData { rodata, offset: 0 }];

        let section = DataSection::new(nodes, 4);
        let rodata = section.rodata();
        assert_eq!(rodata.len(), 1);
        assert_eq!(rodata[0].0, "my_str");
        assert_eq!(rodata[0].2, "test");
    }

    #[test]
    fn test_null_section() {
        let section = NullSection::new();
        assert_eq!(section.name(), ".unknown");
        assert_eq!(section.bytecode().len(), 0);
        assert_eq!(section.size(), 0);
    }

    #[test]
    fn test_shstrtab_section() {
        let names = vec![".text".to_string(), ".data".to_string()];
        let mut section = ShStrTabSection::new(10, names);
        section.set_offset(100);

        assert_eq!(section.name(), ".s");
        assert!(section.size() > 0);

        let bytes = section.bytecode();
        assert!(!bytes.is_empty());
        assert_eq!(bytes[0], 0); // First byte is null
    }

    #[test]
    fn test_dynamic_section_setters() {
        let mut section = DynamicSection::new(5);
        section.set_offset(100);
        section.set_link(3);
        section.set_rel_offset(200);
        section.set_rel_size(48);
        section.set_rel_count(2);
        section.set_dynsym_offset(300);
        section.set_dynstr_offset(400);
        section.set_dynstr_size(50);

        assert_eq!(section.name(), ".dynamic");
        assert!(section.size() > 0);
    }

    #[test]
    fn test_dynamic_section_bytecode_with_rel_count() {
        let mut section = DynamicSection::new(0);
        section.set_rel_count(3);
        assert_eq!(section.size(), 11 * 16); // With rel_count
    }

    #[test]
    fn test_dynamic_section_bytecode_without_rel_count() {
        let section = DynamicSection::new(0);
        assert_eq!(section.size(), 10 * 16); // Without rel_count
    }

    #[test]
    fn test_dynstr_section() {
        let names = vec!["entrypoint".to_string(), "function".to_string()];
        let mut section = DynStrSection::new(8, names);
        section.set_offset(200);

        assert_eq!(section.name(), ".dynstr");

        let bytes = section.bytecode();
        assert_eq!(bytes[0], 0);
        assert_eq!(bytes.len() % 8, 0);
    }

    #[test]
    fn test_dynsym_section() {
        let symbols = vec![
            DynamicSymbol::new(0, 0, 0, 0, 0, 0),
            DynamicSymbol::new(1, 0x12, 0, 1, 0x120, 48),
        ];
        let mut section = DynSymSection::new(15, symbols);
        section.set_offset(300);
        section.set_link(4);

        assert_eq!(section.name(), ".dynsym");
        assert_eq!(section.size(), 2 * 24); // 2 symbols * 24 bytes each
    }

    #[test]
    fn test_rel_dyn_section() {
        let entries = vec![RelDyn::new(0x120, 0x08, 0), RelDyn::new(0x200, 0x0a, 1)];
        let mut section = RelDynSection::new(18, entries);
        section.set_offset(400);
        section.set_link(3);

        assert_eq!(section.name(), ".rel.dyn");
        assert_eq!(section.size(), 2 * 16); // 2 entries * 16 bytes each
    }

    #[test]
    fn test_section_type_enum_code() {
        let inst = Instruction {
            opcode: Opcode::Exit,
            dst: None,
            src: None,
            off: None,
            imm: None,
            span: 0..4,
        };
        let code_section = CodeSection::new(
            vec![ASTNode::Instruction {
                instruction: inst,
                offset: 0,
                origin: None,
            }],
            8,
        );

        let section_type = SectionType::Code(code_section);
        assert_eq!(section_type.name(), ".text");
        assert_eq!(section_type.size(), 8);
    }

    #[test]
    fn test_section_type_set_offset() {
        let mut section = SectionType::Default(NullSection::new());
        section.set_offset(100);

        let mut dyn_section = SectionType::Dynamic(DynamicSection::new(0));
        dyn_section.set_offset(200);
        assert_eq!(dyn_section.offset(), 200);
    }

    #[test]
    fn test_debug_section_types() {
        let names = [
            ".debug_abbrev",
            ".debug_info",
            ".debug_line",
            ".debug_line_str",
        ];
        for name in names {
            let section = SectionType::Debug(DebugSection::new(name, 0, vec![1, 2, 3]));
            assert_eq!(section.name(), name);
            assert_eq!(section.size(), 8);
            assert_eq!(section.bytecode().len(), 8);
            assert!(!section.section_header_bytecode().is_empty());
        }
    }
}
