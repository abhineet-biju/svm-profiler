//! Map interpreter instruction indices to ELF symbols and DWARF inline frames.

use std::{borrow::Cow, ops::Range, rc::Rc};

use addr2line::Context;
use anyhow::{Context as _, Result, ensure};
use gimli::{Dwarf, EndianRcSlice, LittleEndian};
use object::{Object, ObjectSection, ObjectSegment, ObjectSymbol, SegmentFlags, SymbolKind};
use serde::{Deserialize, Serialize};

use crate::hash::FxHashMap;

const SLOT_BYTES: u64 = 8;
type DwarfReader = EndianRcSlice<LittleEndian>;

/// A frame reported by debug information or an unambiguous ELF function symbol.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SourceFrame {
    pub function: Option<String>,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    /// Meaning supported by the qualified function name of this frame.
    pub phase: Option<String>,
}

/// Sorted, non-overlapping address ranges mapping code addresses to interned symbol names.
struct SymbolTable {
    names: Vec<String>,
    /// Strictly ascending `(start_address, Option<name_index>)` transitions.
    ranges: Vec<(u64, Option<u32>)>,
}

impl SymbolTable {
    fn from_elf(file: &object::File<'_>, text: &Range<u64>) -> Self {
        let mut names = Vec::new();
        let mut name_ids = FxHashMap::<String, u32>::default();
        let mut events: Vec<(u64, u32, bool)> = Vec::new();

        for symbol in file.symbols().chain(file.dynamic_symbols()) {
            let start = symbol.address();
            if symbol.kind() != SymbolKind::Text
                || !symbol.is_definition()
                || !text.contains(&start)
            {
                continue;
            }
            let Ok(raw) = symbol.name() else { continue };
            if raw.is_empty() {
                continue;
            }
            // A size-zero symbol identifies its entry only. Extending it to the next
            // symbol can label thousands of instructions incorrectly on stripped builds.
            let end = start.saturating_add(symbol.size().max(1)).min(text.end);
            let demangled = addr2line::demangle_auto(Cow::Borrowed(raw), None).into_owned();
            let id = match name_ids.get(&demangled) {
                Some(&id) => id,
                None => {
                    let Ok(id) = u32::try_from(names.len()) else {
                        continue;
                    };
                    names.push(demangled.clone());
                    name_ids.insert(demangled, id);
                    id
                }
            };
            events.push((start, id, true));
            events.push((end, id, false));
        }

        if events.is_empty() {
            return Self {
                names,
                ranges: Vec::new(),
            };
        }

        events.sort_unstable_by_key(|&(addr, _, _)| addr);
        let mut active = FxHashMap::<u32, usize>::default();
        let mut ranges = Vec::with_capacity(events.len() / 2);
        let mut index = 0;
        while index < events.len() {
            let addr = events[index].0;
            while index < events.len() && events[index].0 == addr {
                let (_, id, starts) = events[index];
                if starts {
                    *active.entry(id).or_default() += 1;
                } else if let Some(count) = active.get_mut(&id) {
                    *count -= 1;
                    if *count == 0 {
                        active.remove(&id);
                    }
                }
                index += 1;
            }
            // Identical code folding can leave several distinct source functions at
            // one address. The symbol table provides no evidence for choosing one.
            let unique = (active.len() == 1).then(|| *active.keys().next().expect("non-empty"));
            if ranges.last().is_none_or(|&(_, prev)| prev != unique) {
                ranges.push((addr, unique));
            }
        }
        Self { names, ranges }
    }

    fn lookup(&self, address: u64) -> Option<&str> {
        let pos = self.ranges.partition_point(|&(start, _)| start <= address);
        let id = self.ranges.get(pos.checked_sub(1)?)?.1?;
        self.names.get(id as usize).map(String::as_str)
    }
}

/// Resolves sBPF instruction indices to DWARF inline frames and ELF function names.
pub struct Symbolizer {
    text: Range<u64>,
    dwarf: Option<Context<DwarfReader>>,
    symbols: SymbolTable,
}

impl Symbolizer {
    /// Load debug information from the executable or a verified companion ELF.
    ///
    /// # Errors
    ///
    /// Returns an error if either ELF is malformed, the companion does not match the
    /// executable's code layout or identity, or DWARF sections fail to parse.
    pub fn from_elf(program: &[u8], sidecar: Option<&[u8]>) -> Result<Self> {
        let elf = parse_sbpf(program)?;
        let text = code_range(&elf)?;
        let symbols = if let Some(bytes) = sidecar {
            let companion = parse_sbpf(bytes).context("invalid symbols ELF")?;
            verify_companion(&elf, &companion, bytes)
                .context("symbols do not match the program")?;
            companion
        } else {
            elf
        };
        let has_dwarf = symbols.section_by_name(".debug_info").is_some()
            || symbols.section_by_name(".debug_line").is_some();
        let dwarf = if has_dwarf {
            let dwarf = Dwarf::load(|id| -> Result<DwarfReader> {
                let data = symbols
                    .section_by_name(id.name())
                    .map(|section| section.uncompressed_data())
                    .transpose()?;
                let bytes = data.map_or_else(Rc::default, |data| Rc::from(data.as_ref()));
                Ok(EndianRcSlice::new(bytes, LittleEndian))
            })?;
            Some(Context::from_dwarf(dwarf).context("reading DWARF")?)
        } else {
            None
        };
        Ok(Self {
            dwarf,
            symbols: SymbolTable::from_elf(&symbols, &text),
            text,
        })
    }

    /// Resolve an instruction index relative to the start of the executable code.
    /// Frames run from the innermost inlined function to the physical function.
    ///
    /// # Errors
    ///
    /// Returns an error if DWARF decoding or symbol demangling fails.
    pub fn resolve(&self, pc: u64) -> Result<Vec<SourceFrame>> {
        let Some(address) = pc
            .checked_mul(SLOT_BYTES)
            .and_then(|offset| self.text.start.checked_add(offset))
        else {
            return Ok(Vec::new());
        };
        if !self.text.contains(&address) {
            return Ok(Vec::new());
        }
        let mut frames = Vec::new();
        if let Some(dwarf) = &self.dwarf {
            let mut locations = dwarf.find_frames(address).skip_all_loads()?;
            while let Some(frame) = locations.next()? {
                let function = frame
                    .function
                    .as_ref()
                    .map(|name| name.demangle())
                    .transpose()?
                    .map(Cow::into_owned);
                let location = frame.location.as_ref();
                frames.push(SourceFrame {
                    phase: function.as_deref().and_then(phase).map(str::to_owned),
                    function,
                    file: location.and_then(|loc| loc.file.map(str::to_owned)),
                    line: location.and_then(|loc| loc.line),
                    column: location.and_then(|loc| loc.column),
                });
            }
        }
        if let Some(name) = self.symbols.lookup(address) {
            if frames.is_empty() {
                frames.push(SourceFrame {
                    function: Some(name.to_owned()),
                    file: None,
                    line: None,
                    column: None,
                    phase: phase(name).map(str::to_owned),
                });
            } else if let Some(outer) = frames.last_mut().filter(|frame| frame.function.is_none()) {
                outer.function = Some(name.to_owned());
                outer.phase = phase(name).map(str::to_owned);
            }
        }
        frames.retain(|frame| {
            frame.function.is_some() || frame.file.is_some() || frame.line.is_some()
        });
        Ok(frames)
    }
}

fn parse_sbpf(bytes: &[u8]) -> Result<object::File<'_>> {
    let file = object::File::parse(bytes).context("reading ELF")?;
    let object::File::Elf64(elf) = &file else {
        anyhow::bail!("expected a 64-bit Solana ELF")
    };
    // The legacy Solana target uses 0x107; newer toolchains emit EM_BPF.
    let machine = elf.elf_header().e_machine.get(elf.endian());
    ensure!(
        file.is_little_endian() && matches!(machine, object::elf::EM_BPF | 0x107),
        "expected a little-endian sBPF ELF"
    );
    Ok(file)
}

fn code_range(file: &object::File<'_>) -> Result<Range<u64>> {
    // sBPF v3 deploy binaries can omit the section table. The stricter loader
    // locates the bytecode in the executable PT_LOAD program header.
    let strict = matches!(file.flags(), object::FileFlags::Elf { e_flags: 3..=4, .. });
    let (start, size) = match file.section_by_name(".text").filter(|_| !strict) {
        Some(section) => (section.address(), section.size()),
        None => {
            let mut code = file.segments().filter(|segment| matches!(segment.flags(), SegmentFlags::Elf { p_flags } if p_flags & object::elf::PF_X != 0));
            let segment = code.next().context("ELF is missing its executable code")?;
            ensure!(code.next().is_none(), "ambiguous executable segments");
            (segment.address(), segment.size())
        }
    };
    ensure!(
        size > 0 && size % SLOT_BYTES == 0,
        "invalid sBPF code length {size}"
    );
    Ok(start..start.checked_add(size).context("code address overflow")?)
}

fn verify_companion(
    program: &object::File<'_>,
    companion: &object::File<'_>,
    companion_bytes: &[u8],
) -> Result<()> {
    ensure!(
        program.entry() == companion.entry()
            && program.flags() == companion.flags()
            && code_range(program)? == code_range(companion)?,
        "entry point, VM version, or code layout differs"
    );
    let segment_count = program.segments().count();
    ensure!(
        segment_count > 0 && segment_count == companion.segments().count(),
        "loadable segment count differs"
    );
    // objcopy --only-keep-debug omits the loaded bytes. Such a file needs an
    // identity written by the linker/objcopy. Addresses alone cannot identify a build.
    let layout_only = companion
        .section_by_name(".text")
        .is_some_and(|text| text.file_range().is_none());
    let linked_crc = program.gnu_debuglink()?.map(|(_, crc)| crc);
    if let Some(expected) = linked_crc {
        // A debug link names a separate file; an unstripped ELF still proves its
        // identity with the loaded bytes even when it is not that linked file.
        if layout_only {
            ensure!(
                crc32fast::hash(companion_bytes) == expected,
                "GNU debuglink checksum differs"
            );
        }
    }
    let program_id = program.build_id()?;
    let companion_id = companion.build_id()?;
    if let (Some(a), Some(b)) = (program_id, companion_id) {
        ensure!(a == b, "GNU build IDs differ");
    }
    if layout_only {
        ensure!(
            linked_crc.is_some()
                || program_id.is_some_and(|id| !id.is_empty() && Some(id) == companion_id),
            "debug-only sidecar lacks a matching GNU build ID or debuglink; supply the unstripped linker output from the same build"
        );
        return Ok(());
    }
    for (loaded, debug) in program.segments().zip(companion.segments()) {
        ensure!(
            loaded.address() == debug.address()
                && loaded.size() == debug.size()
                && loaded.flags() == debug.flags()
                && loaded.data()? == debug.data()?,
            "loadable bytes or layout differ at {:#x}",
            loaded.address()
        );
    }
    // Legacy ELF files can put the dynamic relocation metadata in a separate
    // PT_DYNAMIC outside all PT_LOAD segments.
    if let Some(dynamic) = program.section_by_name(".dynamic") {
        let other = companion
            .section_by_name(".dynamic")
            .context("missing .dynamic section")?;
        ensure!(
            dynamic.address() == other.address() && dynamic.data()? == other.data()?,
            "dynamic relocation metadata differs"
        );
    }
    Ok(())
}

fn phase(name: &str) -> Option<&'static str> {
    if name.starts_with('<')
        && let Some((_, implementation)) = name.rsplit_once(" as ")
        && let Some((trait_name, method)) = implementation.split_once(">::")
    {
        let trait_name = trait_name.split('<').next().unwrap_or(trait_name);
        let method = method.split("::<").next().unwrap_or(method);
        let kind = match (trait_name, method) {
            ("anchor_lang::Accounts", "try_accounts") => Some("Anchor account validation"),
            ("anchor_lang::AccountsExit", "exit") => Some("Anchor account exit"),
            (
                "anchor_lang::AccountDeserialize",
                "try_deserialize" | "try_deserialize_unchecked",
            ) => Some("Anchor account deserialization"),
            ("anchor_lang::AccountSerialize", "try_serialize") => {
                Some("Anchor account serialization")
            }
            (
                "borsh::de::BorshDeserialize",
                "deserialize" | "deserialize_reader" | "array_from_reader",
            ) => Some("Borsh deserialization"),
            ("borsh::ser::BorshSerialize", "serialize") => Some("Borsh serialization"),
            ("pinocchio_token::instructions::CpiWriter", _) => {
                Some("CPI preparation and invocation")
            }
            _ => None,
        };
        if kind.is_some() {
            return kind;
        }
    }
    if name == "pinocchio::entrypoint::deserialize"
        || name.starts_with("pinocchio::entrypoint::deserialize::<")
        || name == "pinocchio::entrypoint::clone_account_view"
        || (name.starts_with("<pinocchio::entrypoint::") && name.ends_with(">::next_account"))
    {
        Some("Pinocchio account parsing")
    } else if name.starts_with("pinocchio::cpi::invoke")
        || name.starts_with("pinocchio::program::invoke")
    {
        Some("Pinocchio CPI wrapper")
    } else if name.starts_with("solana_instruction_view::cpi::")
        || name.starts_with("<solana_instruction_view::cpi::CpiAccount>::")
        || name.starts_with("solana_cpi::invoke")
        || name.starts_with("solana_cpi::cpi::invoke")
        || name.starts_with("solana_invoke::invoke")
        || name.starts_with("solana_program::program::invoke")
        || name.starts_with("anchor_lang::cpi::")
        || name.starts_with("anchor_spl::token::")
        || name.starts_with("anchor_spl::token_interface::")
        || name.starts_with("anchor_spl::associated_token::")
        || ([
            "<pinocchio_token::instructions::",
            "<pinocchio_associated_token_account::instructions::",
            "<pinocchio_system::instructions::",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
            && (name.ends_with(">::invoke") || name.ends_with(">::invoke_signed")))
    {
        Some("CPI preparation and invocation")
    } else if name.starts_with("<anchor_lang::accounts::account_loader::AccountLoader<")
        && (name.contains(">::load")
            || name.contains(">::load_mut")
            || name.contains(">::load_init"))
    {
        Some("Anchor zero-copy account load")
    } else if name.starts_with("bytemuck::from_bytes")
        || name.starts_with("bytemuck::try_from_bytes")
        || name.starts_with("bytemuck::pod_read_unaligned")
    {
        Some("Zero-copy deserialization")
    } else if name.starts_with("solana_program_entrypoint::deserialize")
        || name.starts_with("solana_program::entrypoint::deserialize")
    {
        Some("Solana entrypoint parsing")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Minimal sBPF v3 ELF with a single executable PT_LOAD and no section table.
    fn stripped_elf() -> Vec<u8> {
        let mut bytes = vec![0; 128];
        bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        bytes[16..18].copy_from_slice(&object::elf::ET_DYN.to_le_bytes());
        bytes[18..20].copy_from_slice(&object::elf::EM_BPF.to_le_bytes());
        bytes[20] = 1;
        bytes[24..32].copy_from_slice(&0x1_0000_0000u64.to_le_bytes()); // entry
        bytes[32] = 64; // program headers
        bytes[48] = 3; // e_flags (sBPF v3)
        bytes[52] = 64; // ELF header length
        bytes[54] = 56; // program header length
        bytes[56] = 1; // one program header
        bytes[64] = 1; // PT_LOAD
        bytes[68] = 1; // PF_X
        bytes[72] = 120; // file offset
        bytes[80..88].copy_from_slice(&0x1_0000_0000u64.to_le_bytes());
        bytes[88..96].copy_from_slice(&0x1_0000_0000u64.to_le_bytes());
        bytes[96] = 8; // file length
        bytes[104] = 8; // memory length
        bytes[112] = 8; // alignment
        bytes[120] = 0x95; // exit
        bytes
    }

    #[test]
    fn rejects_a_single_changed_byte_of_code() -> Result<()> {
        let elf = stripped_elf();
        let resolver = Symbolizer::from_elf(&elf, Some(&elf))?;
        assert!(resolver.resolve(0)?.is_empty());
        assert!(resolver.resolve(u64::MAX)?.is_empty());
        let mut changed = elf.clone();
        changed[120] ^= 1;
        assert!(Symbolizer::from_elf(&elf, Some(&changed)).is_err());
        Ok(())
    }

    #[test]
    fn semantic_labels_require_the_implementing_trait_or_qualified_helper() {
        assert_eq!(
            phase("<vault::Deposit as anchor_lang::Accounts<B>>::try_accounts"),
            Some("Anchor account validation")
        );
        assert_eq!(phase("vault::try_accounts"), None);
        assert_eq!(
            phase("<<vault::A as anchor_lang::Accounts<B>>::Marker as vault::Other>::try_accounts"),
            None
        );
        assert_eq!(
            phase("pinocchio::entrypoint::deserialize::<255>"),
            Some("Pinocchio account parsing")
        );
    }
}
