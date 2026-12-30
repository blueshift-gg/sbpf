mod assembly;
pub mod elf_header;
pub mod errors;
pub mod program;
pub mod program_header;
pub mod relocation;
pub mod rodata;
pub mod section_header;
pub mod section_header_entry;

#[cfg(target_arch = "wasm32")]
pub mod wasm;
