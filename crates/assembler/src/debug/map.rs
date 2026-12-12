use {
    crate::{astnode::ASTNode, parser::ProgramLayout, section::Section},
    std::ops::Range,
};

/// Maps addresses in input debug info to the emitted program.
///
/// Input debug info addresses `.text` at the emitted `.text` address plus an
/// instruction's offset before optimization, and `.rodata` where an
/// unoptimized build places it (see [`ProgramLayout::debug_sections`]).
/// Addresses outside both, such as the 0 or -1 that mark removed code, are
/// left unchanged.
#[derive(Debug)]
pub struct AddressMap {
    text_vaddr: u64,
    input_text_size: u64,
    /// One entry per instruction that survived optimization, in order.
    moves: Vec<Move>,
    input_rodata: Range<u64>,
    rodata_vaddr: u64,
}

/// Where an instruction moved to: `.text` offsets before and after
/// optimization.
#[derive(Debug, PartialEq)]
struct Move {
    origin: u64,
    /// The rewritten instruction plus any instructions inserted after it.
    output: Range<u64>,
}

impl AddressMap {
    pub fn new(layout: &ProgramLayout) -> Self {
        let mut moves: Vec<Move> = Vec::new();
        for node in layout.code_section.get_nodes() {
            let ASTNode::Instruction {
                instruction,
                offset,
                origin: Some(origin),
            } = node
            else {
                continue;
            };
            let end = offset + instruction.get_size();
            match moves.last_mut() {
                Some(last) if last.origin == *origin => last.output.end = end,
                _ => moves.push(Move {
                    origin: *origin,
                    output: *offset..end,
                }),
            }
        }
        debug_assert!(moves.is_sorted_by_key(|m| m.origin));

        let input_rodata_vaddr = layout.input_rodata_vaddr();
        // The caller already accounted for its prefix in the input layout.
        let alignment_padding = layout.data_section.alignment_padding;
        let input_rodata_size = layout.data_section.size() - alignment_padding;
        Self {
            text_vaddr: layout.text_vaddr(),
            input_text_size: layout.input_text_size,
            moves,
            input_rodata: input_rodata_vaddr..input_rodata_vaddr + input_rodata_size,
            rodata_vaddr: layout.rodata_vaddr() + alignment_padding,
        }
    }

    /// Maps the address of an instruction or a byte of data. Returns `None`
    /// for an instruction that was removed.
    pub fn pc(&self, address: u64) -> Option<u64> {
        if let Some(offset) = self.text_offset(address) {
            let index = self
                .moves
                .binary_search_by_key(&offset, |m| m.origin)
                .ok()?;
            Some(self.text_vaddr + self.moves[index].output.start)
        } else {
            Some(self.rebase(address))
        }
    }

    /// Maps an address range to the smallest range that covers the output of
    /// every instruction starting in it. Returns `None` if all of them were
    /// removed.
    pub fn range(&self, range: Range<u64>) -> Option<Range<u64>> {
        let Some(start) = self.text_offset(range.start) else {
            let start = self.rebase(range.start);
            return Some(start..start + (range.end - range.start));
        };
        let end = range.end - self.text_vaddr;
        let first = self.moves.partition_point(|m| m.origin < start);
        let last = self.moves.partition_point(|m| m.origin < end);
        let live = &self.moves[first..last];
        Some(
            self.text_vaddr + live.first()?.output.start..self.text_vaddr + live.last()?.output.end,
        )
    }

    fn text_offset(&self, address: u64) -> Option<u64> {
        let offset = address.checked_sub(self.text_vaddr)?;
        (offset < self.input_text_size).then_some(offset)
    }

    /// Moves a `.rodata` address to the emitted `.rodata`, inclusive of the
    /// end so that one-past-the-end addresses move too.
    fn rebase(&self, address: u64) -> u64 {
        if (self.input_rodata.start..=self.input_rodata.end).contains(&address) {
            address - self.input_rodata.start + self.rodata_vaddr
        } else {
            address
        }
    }
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        crate::{
            SbpfArch,
            debug::sample::{self, *},
        },
    };

    #[test]
    fn test_maps_instructions_to_their_new_address() {
        for arch in [SbpfArch::V0, SbpfArch::V3] {
            let layout = sample::layout(arch);
            let text = layout.text_vaddr();
            let map = AddressMap::new(&layout);

            assert_eq!(map.pc(text + F), Some(text + F), "{arch:?}");
            // After the fix-up inserted at 0x08.
            assert_eq!(map.pc(text + 0x08), Some(text + 0x10), "{arch:?}");
            assert_eq!(map.pc(text + 0x10), Some(text + 0x18), "{arch:?}");
            assert_eq!(map.pc(text + G), None, "{arch:?}: g was removed");
            assert_eq!(map.pc(text + G + 8), None, "{arch:?}: g was removed");
            assert_eq!(map.pc(text + H), Some(text + H_OUT), "{arch:?}");
            assert_eq!(
                map.pc(text + 0x04),
                None,
                "{arch:?}: not an instruction start"
            );
        }
    }

    #[test]
    fn test_maps_ranges_to_the_output_of_their_instructions() {
        let layout = sample::layout(SbpfArch::V3);
        let text = layout.text_vaddr();
        let map = AddressMap::new(&layout);

        // f grows by its fix-up.
        assert_eq!(map.range(text + F..text + G), Some(text..text + 0x20));
        assert_eq!(map.range(text + G..text + H), None);
        assert_eq!(
            map.range(text + H..text + INPUT_TEXT_SIZE),
            Some(text + H_OUT..text + OUTPUT_TEXT_SIZE)
        );
        // A range spanning the removed function covers only what is left.
        assert_eq!(
            map.range(text + 0x10..text + INPUT_TEXT_SIZE),
            Some(text + 0x18..text + OUTPUT_TEXT_SIZE)
        );
        assert_eq!(map.range(text..text), None);
    }

    #[test]
    fn test_moves_rodata_to_follow_the_emitted_text() {
        // v0 input puts rodata right after the unoptimized text, the output
        // right after the emitted text, which is 8 bytes shorter.
        let layout = sample::layout(SbpfArch::V0);
        let map = AddressMap::new(&layout);
        let input_rodata = layout.text_vaddr() + INPUT_TEXT_SIZE;
        let rodata = layout.rodata_vaddr();
        assert_eq!(rodata, input_rodata - 8);
        assert_eq!(map.pc(input_rodata + 4), Some(rodata + 4));
        assert_eq!(
            map.range(input_rodata..input_rodata + 8),
            Some(rodata..rodata + 8)
        );

        // v3 rodata never moves.
        let layout = sample::layout(SbpfArch::V3);
        let map = AddressMap::new(&layout);
        assert_eq!(map.pc(4), Some(4));
    }

    #[test]
    fn test_leaves_other_addresses_unchanged() {
        let layout = sample::layout(SbpfArch::V0);
        let map = AddressMap::new(&layout);
        assert_eq!(map.pc(0), Some(0));
        assert_eq!(map.pc(u64::MAX), Some(u64::MAX));
    }
}
