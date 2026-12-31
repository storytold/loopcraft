//! VST3 preset v1. Keep the project's compact component/controller pair independent
//! of the file's directory and optional metadata. See Steinberg's vstpresetfile.cpp.

use super::MAX_STATE;

const MAGIC: &[u8; 4] = b"LCV3";
const HEADER: usize = 48;
const ENTRY: usize = 20;

/// The internal state envelope used by existing projects.
pub fn pack(component: &[u8], controller: &[u8]) -> Option<Vec<u8>> {
    let len = component.len().checked_add(controller.len())?.checked_add(8)?;
    if len > MAX_STATE {
        return None;
    }
    let mut bytes = Vec::with_capacity(len);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&u32::try_from(component.len()).ok()?.to_le_bytes());
    bytes.extend_from_slice(component);
    bytes.extend_from_slice(controller);
    Some(bytes)
}

pub fn split(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (size, parts) = bytes.strip_prefix(MAGIC)?.split_first_chunk::<4>()?;
    parts.split_at_checked(u32::from_le_bytes(*size) as usize)
}

/// Projects identify the raw TUID. Preset files use FUID::toString, which writes
/// the first three Windows GUID fields in numeric order.
fn class(id: &str) -> Option<String> {
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut digits = id.to_ascii_uppercase().into_bytes();
    if cfg!(windows) {
        for group in [0..8, 8..12, 12..16] {
            let field = digits.get_mut(group)?;
            field.reverse();
            for pair in field.chunks_exact_mut(2) {
                pair.reverse();
            }
        }
    }
    String::from_utf8(digits).ok()
}

fn size(bytes: &[u8]) -> Option<usize> {
    usize::try_from(u64::from_le_bytes(bytes.try_into().ok()?)).ok()
}

/// Validate the class and every range before copying either state. Ignore optional
/// chunks including the XML metadata, which the processor never sees.
pub fn read(id: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    let header = bytes.get(..HEADER)?;
    if header.get(..8)? != b"VST3\x01\x00\x00\x00" || !header.get(8..40)?.eq_ignore_ascii_case(class(id)?.as_bytes()) {
        return None;
    }
    let offset = size(header.get(40..)?)?;
    let payload = bytes.get(HEADER..offset)?;
    let list = bytes.get(offset..)?.strip_prefix(b"List")?;
    let (count, entries) = list.split_first_chunk::<4>()?;
    let count = u32::from_le_bytes(*count) as usize;
    if !(1..=128).contains(&count) {
        return None;
    }
    let (mut component, mut controller) = (None, None);
    let mut ranges = Vec::with_capacity(count);
    for entry in entries.get(..count * ENTRY)?.chunks_exact(ENTRY) {
        let start = size(entry.get(4..12)?)?.checked_sub(HEADER)?;
        let end = start.checked_add(size(entry.get(12..)?)?)?;
        let chunk = payload.get(start..end)?;
        if start < end {
            if ranges.iter().any(|&(a, b)| a < end && start < b) {
                return None;
            }
            ranges.push((start, end));
        }
        match entry.get(..4)? {
            b"Comp" => {
                if component.replace(chunk).is_some() {
                    return None;
                }
            }
            b"Cont" => {
                if controller.replace(chunk).is_some() {
                    return None;
                }
            }
            _ => {}
        }
    }
    pack(component?, controller.unwrap_or_default())
}

pub fn write(id: &str, state: &[u8]) -> Option<Vec<u8>> {
    let (component, controller) = split(state)?;
    let directory = HEADER.checked_add(component.len())?.checked_add(controller.len())?;
    let count = if controller.is_empty() { 1u32 } else { 2 };
    let mut out = Vec::with_capacity(directory + 8 + ENTRY * count as usize);
    out.extend_from_slice(b"VST3");
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(class(id)?.as_bytes());
    out.extend_from_slice(&(directory as u64).to_le_bytes());
    out.extend_from_slice(component);
    out.extend_from_slice(controller);
    out.extend_from_slice(b"List");
    out.extend_from_slice(&count.to_le_bytes());
    let mut offset = HEADER as u64;
    for (name, chunk) in [(b"Comp", component), (b"Cont", controller)].into_iter().take(count as usize) {
        out.extend_from_slice(name);
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&(chunk.len() as u64).to_le_bytes());
        offset += chunk.len() as u64;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "00112233445566778899AABBCCDDEEFF";

    #[test]
    fn preset_keeps_both_states_and_requires_the_right_class() {
        for controller in [b"editor".as_slice(), &[]] {
            let state = pack(b"audio", controller).unwrap();
            let bytes = write(ID, &state).unwrap();
            let expected = if cfg!(windows) { "33221100554477668899AABBCCDDEEFF" } else { ID };
            assert_eq!(&bytes[8..40], expected.as_bytes());
            assert_eq!(read(ID, &bytes), Some(state));
            assert!(read("FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF", &bytes).is_none());
            for end in 0..bytes.len() {
                assert!(read(ID, &bytes[..end]).is_none());
            }
        }
    }

    #[test]
    fn preset_rejects_overlaps_duplicate_states_and_overflow() {
        let state = pack(b"one", b"two").unwrap();
        let bytes = write(ID, &state).unwrap();
        let second = bytes.len() - ENTRY;
        for (index, replace) in [(second, b"Comp".as_slice()), (second + 4, &48u64.to_le_bytes()), (second + 12, &u64::MAX.to_le_bytes())] {
            let mut bad = bytes.clone();
            bad[index..index + replace.len()].copy_from_slice(replace);
            assert!(read(ID, &bad).is_none());
        }
    }
}
