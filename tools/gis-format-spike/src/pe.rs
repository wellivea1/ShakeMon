//! Small, bounded PE import-table reader for the Windows packaging receipt.

use std::collections::BTreeSet;

const DOS_PE_POINTER: usize = 0x3c;
const COFF_HEADER_BYTES: usize = 20;
const SECTION_HEADER_BYTES: usize = 40;
const IMPORT_DESCRIPTOR_BYTES: usize = 20;
const DELAY_IMPORT_DESCRIPTOR_BYTES: usize = 32;
const MAX_SECTIONS: usize = 96;
const MAX_IMPORTS: usize = 512;
const MAX_DLL_NAME_BYTES: usize = 260;

/// Parsed packaging properties needed by EXP-0006.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PeReceipt {
    /// `PE32` or `PE32+`.
    pub format: &'static str,
    /// COFF machine value.
    pub machine: u16,
    /// Normalized, sorted ordinary import DLL names.
    pub imported_dlls: Vec<String>,
    /// Normalized, sorted delay-import DLL names.
    pub delay_imported_dlls: Vec<String>,
}

#[derive(Clone, Copy, Debug)]
struct Section {
    virtual_address: u32,
    virtual_size: u32,
    raw_offset: u32,
    raw_size: u32,
}

/// Reads only bounded PE headers and DLL-name tables; it never loads the file.
pub fn parse(bytes: &[u8]) -> anyhow::Result<PeReceipt> {
    if bytes.get(..2) != Some(b"MZ") {
        anyhow::bail!("release executable does not have an MZ header")
    }
    let pe_offset = usize::try_from(read_u32(bytes, DOS_PE_POINTER)?)?;
    if bytes.get(pe_offset..checked_add(pe_offset, 4)?) != Some(b"PE\0\0") {
        anyhow::bail!("release executable does not have a PE signature")
    }
    let coff = checked_add(pe_offset, 4)?;
    let machine = read_u16(bytes, coff)?;
    let section_count = usize::from(read_u16(bytes, checked_add(coff, 2)?)?);
    if section_count == 0 || section_count > MAX_SECTIONS {
        anyhow::bail!("PE section count {section_count} is outside the bounded profile")
    }
    let optional_size = usize::from(read_u16(bytes, checked_add(coff, 16)?)?);
    let optional = checked_add(coff, COFF_HEADER_BYTES)?;
    let optional_end = checked_add(optional, optional_size)?;
    require_range(bytes, optional, optional_size)?;
    let magic = read_u16(bytes, optional)?;
    let (format, image_base, directory_count_offset, directories_offset) = match magic {
        0x010b => (
            "PE32",
            u64::from(read_u32(bytes, checked_add(optional, 28)?)?),
            checked_add(optional, 92)?,
            checked_add(optional, 96)?,
        ),
        0x020b => (
            "PE32+",
            read_u64(bytes, checked_add(optional, 24)?)?,
            checked_add(optional, 108)?,
            checked_add(optional, 112)?,
        ),
        other => anyhow::bail!("unsupported PE optional-header magic 0x{other:04x}"),
    };
    let directory_count = usize::try_from(read_u32(bytes, directory_count_offset)?)?;
    let section_table = optional_end;
    let sections_bytes = section_count
        .checked_mul(SECTION_HEADER_BYTES)
        .ok_or_else(|| anyhow::anyhow!("PE section table length overflow"))?;
    require_range(bytes, section_table, sections_bytes)?;
    let mut sections = Vec::with_capacity(section_count);
    for index in 0..section_count {
        let base = checked_add(
            section_table,
            index
                .checked_mul(SECTION_HEADER_BYTES)
                .ok_or_else(|| anyhow::anyhow!("PE section offset overflow"))?,
        )?;
        sections.push(Section {
            virtual_size: read_u32(bytes, checked_add(base, 8)?)?,
            virtual_address: read_u32(bytes, checked_add(base, 12)?)?,
            raw_size: read_u32(bytes, checked_add(base, 16)?)?,
            raw_offset: read_u32(bytes, checked_add(base, 20)?)?,
        });
    }

    let imported_dlls = if directory_count > 1 {
        let (rva, size) = directory(bytes, directories_offset, 1)?;
        parse_imports(
            bytes,
            &sections,
            rva,
            size,
            IMPORT_DESCRIPTOR_BYTES,
            12,
            None,
        )?
    } else {
        Vec::new()
    };
    let delay_imported_dlls = if directory_count > 13 {
        let (rva, size) = directory(bytes, directories_offset, 13)?;
        parse_imports(
            bytes,
            &sections,
            rva,
            size,
            DELAY_IMPORT_DESCRIPTOR_BYTES,
            4,
            Some(image_base),
        )?
    } else {
        Vec::new()
    };
    Ok(PeReceipt {
        format,
        machine,
        imported_dlls,
        delay_imported_dlls,
    })
}

fn directory(bytes: &[u8], start: usize, index: usize) -> anyhow::Result<(u32, u32)> {
    let offset = checked_add(
        start,
        index
            .checked_mul(8)
            .ok_or_else(|| anyhow::anyhow!("PE data-directory offset overflow"))?,
    )?;
    Ok((
        read_u32(bytes, offset)?,
        read_u32(bytes, checked_add(offset, 4)?)?,
    ))
}

fn parse_imports(
    bytes: &[u8],
    sections: &[Section],
    table_rva: u32,
    table_size: u32,
    descriptor_bytes: usize,
    name_field: usize,
    delay_image_base: Option<u64>,
) -> anyhow::Result<Vec<String>> {
    if table_rva == 0 || table_size == 0 {
        return Ok(Vec::new());
    }
    let table = rva_to_offset(bytes, sections, table_rva)?;
    let declared_descriptors = usize::try_from(table_size)? / descriptor_bytes;
    let limit = declared_descriptors.clamp(1, MAX_IMPORTS);
    let mut names = BTreeSet::new();
    let mut terminated = false;
    for index in 0..limit {
        let offset = checked_add(
            table,
            index
                .checked_mul(descriptor_bytes)
                .ok_or_else(|| anyhow::anyhow!("PE import descriptor offset overflow"))?,
        )?;
        let descriptor = bytes
            .get(offset..checked_add(offset, descriptor_bytes)?)
            .ok_or_else(|| anyhow::anyhow!("PE import descriptor exceeds file"))?;
        if descriptor.iter().all(|value| *value == 0) {
            terminated = true;
            break;
        }
        let mut name_address = read_u32(bytes, checked_add(offset, name_field)?)?;
        if let Some(image_base) = delay_image_base {
            let attributes = read_u32(bytes, offset)?;
            if attributes & 1 == 0 {
                let address = u64::from(name_address);
                if address < image_base {
                    anyhow::bail!("delay-import name VA precedes the image base")
                }
                name_address = u32::try_from(address - image_base)?;
            }
        }
        if name_address == 0 {
            anyhow::bail!("PE import descriptor has a zero DLL-name address")
        }
        let name_offset = rva_to_offset(bytes, sections, name_address)?;
        let name = read_ascii_z(bytes, name_offset)?;
        names.insert(name.to_ascii_lowercase());
    }
    if !terminated {
        anyhow::bail!("PE import table has no bounded zero descriptor")
    }
    Ok(names.into_iter().collect())
}

fn rva_to_offset(bytes: &[u8], sections: &[Section], rva: u32) -> anyhow::Result<usize> {
    for section in sections {
        let span = section.virtual_size.max(section.raw_size);
        let Some(end) = section.virtual_address.checked_add(span) else {
            continue;
        };
        if rva < section.virtual_address || rva >= end {
            continue;
        }
        let delta = rva - section.virtual_address;
        if delta >= section.raw_size {
            anyhow::bail!("PE RVA points into an unbacked virtual section range")
        }
        let offset = section
            .raw_offset
            .checked_add(delta)
            .ok_or_else(|| anyhow::anyhow!("PE RVA-to-file offset overflow"))?;
        let offset = usize::try_from(offset)?;
        if offset >= bytes.len() {
            anyhow::bail!("PE RVA resolves beyond the file")
        }
        return Ok(offset);
    }
    anyhow::bail!("PE RVA 0x{rva:08x} is not backed by a section")
}

fn read_ascii_z(bytes: &[u8], offset: usize) -> anyhow::Result<String> {
    let available = bytes
        .get(offset..)
        .ok_or_else(|| anyhow::anyhow!("PE DLL-name offset exceeds file"))?;
    let end = available
        .iter()
        .take(MAX_DLL_NAME_BYTES)
        .position(|value| *value == 0)
        .ok_or_else(|| anyhow::anyhow!("PE DLL name is unterminated or overlong"))?;
    let name = std::str::from_utf8(&available[..end])?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|value| value.is_ascii_alphanumeric() || matches!(value, b'.' | b'-' | b'_'))
    {
        anyhow::bail!("PE DLL name is outside the bounded ASCII profile")
    }
    Ok(name.to_owned())
}

fn read_u16(bytes: &[u8], offset: usize) -> anyhow::Result<u16> {
    let value: [u8; 2] = bytes
        .get(offset..checked_add(offset, 2)?)
        .ok_or_else(|| anyhow::anyhow!("PE u16 exceeds file"))?
        .try_into()?;
    Ok(u16::from_le_bytes(value))
}

fn read_u32(bytes: &[u8], offset: usize) -> anyhow::Result<u32> {
    let value: [u8; 4] = bytes
        .get(offset..checked_add(offset, 4)?)
        .ok_or_else(|| anyhow::anyhow!("PE u32 exceeds file"))?
        .try_into()?;
    Ok(u32::from_le_bytes(value))
}

fn read_u64(bytes: &[u8], offset: usize) -> anyhow::Result<u64> {
    let value: [u8; 8] = bytes
        .get(offset..checked_add(offset, 8)?)
        .ok_or_else(|| anyhow::anyhow!("PE u64 exceeds file"))?
        .try_into()?;
    Ok(u64::from_le_bytes(value))
}

fn checked_add(left: usize, right: usize) -> anyhow::Result<usize> {
    left.checked_add(right)
        .ok_or_else(|| anyhow::anyhow!("PE offset overflow"))
}

fn require_range(bytes: &[u8], offset: usize, length: usize) -> anyhow::Result<()> {
    let end = checked_add(offset, length)?;
    if bytes.get(offset..end).is_none() {
        anyhow::bail!("PE range exceeds file")
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_bounded_pe32_plus_imports() -> anyhow::Result<()> {
        let mut bytes = vec![0_u8; 0x500];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&0x80_u32.to_le_bytes());
        bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
        bytes[0x84..0x86].copy_from_slice(&0x8664_u16.to_le_bytes());
        bytes[0x86..0x88].copy_from_slice(&1_u16.to_le_bytes());
        bytes[0x94..0x96].copy_from_slice(&0xf0_u16.to_le_bytes());
        bytes[0x98..0x9a].copy_from_slice(&0x020b_u16.to_le_bytes());
        bytes[0x98 + 108..0x98 + 112].copy_from_slice(&16_u32.to_le_bytes());
        let import_directory = 0x98 + 112 + 8;
        bytes[import_directory..import_directory + 4].copy_from_slice(&0x1010_u32.to_le_bytes());
        bytes[import_directory + 4..import_directory + 8].copy_from_slice(&40_u32.to_le_bytes());
        let section = 0x98 + 0xf0;
        bytes[section + 8..section + 12].copy_from_slice(&0x300_u32.to_le_bytes());
        bytes[section + 12..section + 16].copy_from_slice(&0x1000_u32.to_le_bytes());
        bytes[section + 16..section + 20].copy_from_slice(&0x300_u32.to_le_bytes());
        bytes[section + 20..section + 24].copy_from_slice(&0x200_u32.to_le_bytes());
        let descriptor = 0x210;
        bytes[descriptor + 12..descriptor + 16].copy_from_slice(&0x1080_u32.to_le_bytes());
        bytes[0x280..0x28d].copy_from_slice(b"KERNEL32.dll\0");

        let receipt = parse(&bytes)?;
        assert_eq!(receipt.format, "PE32+");
        assert_eq!(receipt.machine, 0x8664);
        assert_eq!(receipt.imported_dlls, ["kernel32.dll"]);
        assert!(receipt.delay_imported_dlls.is_empty());
        Ok(())
    }

    #[test]
    fn rejects_unterminated_import_table() {
        let mut bytes = vec![0_u8; 0x500];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&0x80_u32.to_le_bytes());
        bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
        bytes[0x84..0x86].copy_from_slice(&0x8664_u16.to_le_bytes());
        bytes[0x86..0x88].copy_from_slice(&1_u16.to_le_bytes());
        bytes[0x94..0x96].copy_from_slice(&0xf0_u16.to_le_bytes());
        bytes[0x98..0x9a].copy_from_slice(&0x020b_u16.to_le_bytes());
        bytes[0x98 + 108..0x98 + 112].copy_from_slice(&16_u32.to_le_bytes());
        let import_directory = 0x98 + 112 + 8;
        bytes[import_directory..import_directory + 4].copy_from_slice(&0x1010_u32.to_le_bytes());
        bytes[import_directory + 4..import_directory + 8].copy_from_slice(&20_u32.to_le_bytes());
        let section = 0x98 + 0xf0;
        bytes[section + 8..section + 12].copy_from_slice(&0x300_u32.to_le_bytes());
        bytes[section + 12..section + 16].copy_from_slice(&0x1000_u32.to_le_bytes());
        bytes[section + 16..section + 20].copy_from_slice(&0x300_u32.to_le_bytes());
        bytes[section + 20..section + 24].copy_from_slice(&0x200_u32.to_le_bytes());
        bytes[0x210 + 12..0x210 + 16].copy_from_slice(&0x1080_u32.to_le_bytes());
        bytes[0x280..0x28d].copy_from_slice(b"KERNEL32.dll\0");
        assert!(parse(&bytes).is_err());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn reads_the_actual_test_executable_without_loading_imports() -> anyhow::Result<()> {
        let receipt = parse(&std::fs::read(std::env::current_exe()?)?)?;
        assert_eq!(receipt.format, "PE32+");
        assert_eq!(receipt.machine, 0x8664);
        assert!(!receipt.imported_dlls.is_empty());
        Ok(())
    }
}
