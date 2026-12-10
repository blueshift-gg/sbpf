use {
    super::AddressMap,
    crate::section::DebugSection,
    gimli::{
        DW_AT_low_pc, DW_TAG_subprogram, EndianSlice, LittleEndian, SectionId, constants,
        read::{self, AttributeValue as ReadValue},
        write::{
            self, Address, AttributeValue, ConvertError, ConvertLineSequenceEnd, ConvertResult,
            ConvertUnit, ConvertUnitEntry, EndianVec, FilterUnitEntry, FilterUnitSection, Location,
            LocationList, Range, RangeList, Sections, UnitEntryId,
        },
    },
};

type Reader<'a> = EndianSlice<'a, LittleEndian>;

/// Rewrites input DWARF for the emitted program.
///
/// Every address goes through `map`. Line rows, ranges and locations of
/// removed code are dropped, and so are the DIEs of removed functions. String
/// and address tables are rebuilt, so the output never needs
/// `.debug_str_offsets` or `.debug_addr`. Accelerator tables and
/// `.debug_frame` are not carried over.
pub fn relink_dwarf(
    sections: &[DebugSection],
    map: &AddressMap,
) -> ConvertResult<Vec<DebugSection>> {
    let load = |id: SectionId| -> read::Result<Reader<'_>> {
        let data = sections
            .iter()
            .find(|section| section.name() == id.name())
            .map_or(&[][..], DebugSection::data);
        Ok(EndianSlice::new(data, LittleEndian))
    };
    let input = read::Dwarf::load(load)?;

    let mut output = write::Dwarf::default();
    let mut convert = output.convert_with_filter(live_entries(&input, map)?)?;
    while let Some((mut unit, root)) = convert.read_unit()? {
        convert_line_program(&mut unit, map)?;
        let root_id = unit.unit.root();
        convert_attributes(&mut unit, root_id, &root, map)?;
        let mut entry = unit.null_entry();
        while let Some(id) = unit.read_entry(&mut entry)? {
            // Entries without a reserved id were filtered out.
            let Some(id) = id else { continue };
            let id = unit.add_entry(Some(id), &entry);
            convert_attributes(&mut unit, id, &entry, map)?;
        }
    }

    let mut written = Sections::new(EndianVec::new(LittleEndian));
    output.write(&mut written)?;
    let mut result = Vec::new();
    written.for_each(|id, data| {
        if !data.slice().is_empty() {
            result.push(DebugSection::new(id.name(), 0, data.slice().to_vec()));
        }
        Ok::<_, ConvertError>(())
    })?;
    Ok(result)
}

/// Keeps every DIE except those of removed functions. A removed function's
/// DIE is still kept if a live DIE refers to it; its addresses are then
/// dropped by [`convert_attributes`].
fn live_entries<'a>(
    input: &'a read::Dwarf<Reader<'a>>,
    map: &AddressMap,
) -> ConvertResult<FilterUnitSection<'a, Reader<'a>>> {
    let mut filter = FilterUnitSection::new(input)?;
    while let Some(mut unit) = filter.read_unit()? {
        let mut entry = unit.null_entry();
        let mut removed_depth = None;
        while unit.read_entry(&mut entry)? {
            if removed_depth.is_some_and(|depth| entry.depth > depth) {
                continue;
            }
            removed_depth = None;
            if entry.tag == DW_TAG_subprogram && is_removed(&entry, map)? {
                removed_depth = Some(entry.depth);
                continue;
            }
            unit.require_entry(entry.offset);
        }
    }
    Ok(filter)
}

fn is_removed(entry: &FilterUnitEntry<'_, Reader<'_>>, map: &AddressMap) -> ConvertResult<bool> {
    let Some(attr) = entry.attr(DW_AT_low_pc) else {
        return Ok(false);
    };
    let Some(low_pc) = entry.read_unit.attr_address(attr.value())? else {
        return Ok(false);
    };
    Ok(map.pc(low_pc).is_none())
}

/// Rebuilds the unit's line program: each sequence moves to where its code
/// went, rows of removed instructions are dropped, and so are sequences left
/// without rows.
fn convert_line_program(
    unit: &mut ConvertUnit<'_, Reader<'_>>,
    map: &AddressMap,
) -> ConvertResult<()> {
    let Some(mut program) = unit.read_line_program(None, None)? else {
        return Ok(());
    };
    while let Some(sequence) = program.read_sequence()? {
        let Some(start) = sequence.start else {
            continue;
        };
        let end = match sequence.end {
            ConvertLineSequenceEnd::Length(length) => start + length,
            ConvertLineSequenceEnd::Address(address) => address,
        };
        let Some(range) = map.range(start..end) else {
            continue;
        };
        program.set_address(Address::Constant(range.start));
        for mut row in sequence.rows {
            let Some(address) = map.pc(start + row.address_offset) else {
                continue;
            };
            row.address_offset = address - range.start;
            program.generate_row(row);
        }
        program.end_sequence(range.end - range.start);
    }
    let (program, files) = program.program();
    unit.set_line_program(program, files);
    Ok(())
}

/// Converts a DIE's attributes, mapping every address. An attribute whose
/// address belongs to removed code is dropped.
fn convert_attributes<'d>(
    unit: &mut ConvertUnit<'_, Reader<'d>>,
    id: UnitEntryId,
    entry: &ConvertUnitEntry<'_, Reader<'d>>,
    map: &AddressMap,
) -> ConvertResult<()> {
    let read_unit = entry.read_unit;
    let low_pc = match entry.attr(DW_AT_low_pc) {
        Some(attr) => read_unit.attr_address(attr.value())?,
        None => None,
    };
    let convert_address = |address| map.pc(address).map(Address::Constant);

    for attr in &entry.attrs {
        let value = match (attr.name(), attr.value()) {
            // A GNU extension gimli cannot convert; it only refines locations.
            (constants::DW_AT_GNU_locviews, _) => None,
            (constants::DW_AT_high_pc, value) => convert_high_pc(read_unit, value, low_pc, map)?,
            (constants::DW_AT_ranges, ReadValue::RangeListsRef(offset)) => convert_ranges(
                unit,
                read_unit.ranges_offset_from_raw(offset),
                read_unit,
                map,
            )?,
            (constants::DW_AT_ranges, ReadValue::DebugRngListsIndex(index)) => {
                convert_ranges(unit, read_unit.ranges_offset(index)?, read_unit, map)?
            }
            (_, ReadValue::LocationListsRef(offset)) => {
                convert_locations(unit, offset, read_unit, map)?
            }
            (_, ReadValue::DebugLocListsIndex(index)) => {
                convert_locations(unit, read_unit.locations_offset(index)?, read_unit, map)?
            }
            _ => match unit.convert_attribute_value(read_unit, attr, &convert_address) {
                Ok(value) => Some(value),
                Err(ConvertError::InvalidAddress) => None,
                Err(error) => return Err(error),
            },
        };
        if let Some(value) = value {
            unit.unit.get_mut(id).set(attr.name(), value);
        }
    }
    Ok(())
}

/// `DW_AT_high_pc` is an address, or more often a length from `low_pc`; either
/// way it has to follow the end of the function, which grows by any
/// instructions inserted into it.
fn convert_high_pc<'d>(
    read_unit: read::UnitRef<'_, Reader<'d>>,
    value: ReadValue<Reader<'d>>,
    low_pc: Option<u64>,
    map: &AddressMap,
) -> ConvertResult<Option<AttributeValue>> {
    let Some(low_pc) = low_pc else {
        return Ok(None);
    };
    let (high_pc, is_length) = match read_unit.attr_address(value)? {
        Some(address) => (address, false),
        None => match value.udata_value() {
            Some(length) => (low_pc + length, true),
            None => return Ok(None),
        },
    };
    let (Some(new_low_pc), Some(range)) = (map.pc(low_pc), map.range(low_pc..high_pc)) else {
        return Ok(None);
    };
    Ok(Some(if is_length {
        AttributeValue::Udata(range.end - new_low_pc)
    } else {
        AttributeValue::Address(Address::Constant(range.end))
    }))
}

fn convert_ranges<'d>(
    unit: &mut ConvertUnit<'_, Reader<'d>>,
    offset: gimli::RangeListsOffset,
    read_unit: read::UnitRef<'_, Reader<'d>>,
    map: &AddressMap,
) -> ConvertResult<Option<AttributeValue>> {
    let mut ranges = Vec::new();
    let mut input = read_unit.ranges(offset)?;
    while let Some(range) = input.next()? {
        if let Some(range) = map.range(range.begin..range.end) {
            ranges.push(Range::StartEnd {
                begin: Address::Constant(range.start),
                end: Address::Constant(range.end),
            });
        }
    }
    if ranges.is_empty() {
        return Ok(None);
    }
    // DWARF 4 reads list entries relative to the unit's base address unless
    // a base address entry says otherwise; the addresses here are absolute.
    ranges.insert(
        0,
        Range::BaseAddress {
            address: Address::Constant(0),
        },
    );
    let id = unit.unit.ranges.add(RangeList(ranges));
    Ok(Some(AttributeValue::RangeListRef(id)))
}

fn convert_locations<'d>(
    unit: &mut ConvertUnit<'_, Reader<'d>>,
    offset: gimli::LocationListsOffset,
    read_unit: read::UnitRef<'_, Reader<'d>>,
    map: &AddressMap,
) -> ConvertResult<Option<AttributeValue>> {
    let convert_address = |address| map.pc(address).map(Address::Constant);
    let mut locations = Vec::new();
    let mut input = read_unit.locations(offset)?;
    while let Some(location) = input.next()? {
        let Some(range) = map.range(location.range.begin..location.range.end) else {
            continue;
        };
        let data = match unit.convert_expression(read_unit, location.data, &convert_address) {
            Ok(data) => data,
            Err(ConvertError::InvalidAddress) => continue,
            Err(error) => return Err(error),
        };
        locations.push(Location::StartEnd {
            begin: Address::Constant(range.start),
            end: Address::Constant(range.end),
            data,
        });
    }
    if locations.is_empty() {
        return Ok(None);
    }
    // Absolute addresses, as for ranges in `convert_ranges`.
    locations.insert(
        0,
        Location::BaseAddress {
            address: Address::Constant(0),
        },
    );
    let id = unit.unit.locations.add(LocationList(locations));
    Ok(Some(AttributeValue::LocationListRef(id)))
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
    fn test_relink_follows_optimized_code() {
        for arch in [SbpfArch::V0, SbpfArch::V3] {
            for version in [4, 5] {
                let layout = sample::layout(arch);
                let map = AddressMap::new(&layout);
                let text = layout.text_vaddr();
                let input = input_dwarf(version, &layout);

                let output = relink_dwarf(&input, &map).unwrap();

                let expected = Summary {
                    ranges: vec![
                        ("lib.rs".to_string(), vec![text..text + OUTPUT_TEXT_SIZE]),
                        // f grows by the fix-up inserted after its first instruction.
                        ("f".to_string(), vec![text..text + 0x20]),
                        // The block keeps only the part outside the removed g.
                        ("block".to_string(), vec![text + 0x10..text + 0x18]),
                        ("h".to_string(), vec![text + H_OUT..text + OUTPUT_TEXT_SIZE]),
                    ],
                    // g and its local are gone.
                    names: vec!["local".to_string(), "DATA".to_string()],
                    rows: vec![
                        (text, Some(1)),
                        (text + 0x10, Some(2)),
                        (text + 0x18, Some(3)),
                        (text + H_OUT, Some(20)),
                        (text + OUTPUT_TEXT_SIZE, None),
                    ],
                    locations: vec![(text + 0x10, text + 0x18)],
                    addresses: vec![layout.rodata_vaddr() + 4],
                };
                assert_eq!(summarize(&output), expected, "{arch:?} DWARF {version}");
                let names: Vec<_> = output.iter().map(DebugSection::name).collect();
                assert!(
                    names.iter().all(|name| name.len() <= 16),
                    "{arch:?} DWARF {version}: {names:?}"
                );
            }
        }
    }

    #[test]
    fn test_relink_without_optimization_keeps_addresses() {
        for arch in [SbpfArch::V0, SbpfArch::V3] {
            for version in [4, 5] {
                let layout = sample::unoptimized_layout(arch);
                let input = input_dwarf(version, &layout);

                let output = relink_dwarf(&input, &AddressMap::new(&layout)).unwrap();

                assert_eq!(
                    summarize(&output),
                    summarize(&input),
                    "{arch:?} DWARF {version}"
                );
            }
        }
    }
}
