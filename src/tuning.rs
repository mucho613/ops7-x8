//! Adapter for the Master Tune setting observed in OPS7 1.132's VST3 state.
//! Never touches general MIDI tuning, per-operator detune, or pitch bend.
use std::io::{Read, Write};
pub const CENTS_PER_STEP: f32 = 150. / 128.;
pub fn quantized(cents: f32) -> f32 {
    (cents / CENTS_PER_STEP).round() * CENTS_PER_STEP
}
const TABLE: &[u8] = b".ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+";
fn decode(s: &str) -> Result<Vec<u8>, String> {
    let (n, s) = s.split_once('.').ok_or("Invalid JUCE encoding")?;
    let n: usize = n.parse().map_err(|_| "Invalid state length")?;
    if n > 32 * 1024 * 1024 || s.len() != (n * 8).div_ceil(6) {
        return Err("Invalid state size".into());
    }
    let mut b = vec![0; n];
    for (i, c) in s.bytes().enumerate() {
        let v = TABLE
            .iter()
            .position(|&x| x == c)
            .ok_or("Invalid state character")? as u8;
        let bit = i * 6;
        let j = bit / 8;
        let shift = bit % 8;
        if j < n {
            b[j] |= v << shift;
        }
        if shift > 2 && j + 1 < n {
            b[j + 1] |= v >> (8 - shift);
        }
    }
    Ok(b)
}
fn encode(b: &[u8]) -> String {
    let mut s = format!("{}.", b.len());
    for i in 0..(b.len() * 8).div_ceil(6) {
        let bit = i * 6;
        let j = bit / 8;
        let shift = bit % 8;
        let mut v = b[j] >> shift;
        if shift > 2 && j + 1 < b.len() {
            v |= b[j + 1] << (8 - shift);
        }
        s.push(TABLE[(v & 63) as usize] as char);
    }
    s
}
pub fn retune(state: &[u8], cents: f32) -> Result<Vec<u8>, String> {
    if !cents.is_finite() || cents.abs() > 100. {
        return Err("Tuning outside ±100 cent".into());
    }
    if state.len() < 9 || &state[..4] != b"VC2!" {
        return Err("Unsupported JUCE state".into());
    }
    let xml = std::str::from_utf8(&state[8..])
        .map_err(|_| "Invalid state XML")?
        .trim_end_matches('\0');
    if u32::from_le_bytes(state[4..8].try_into().unwrap()) as usize != xml.len() {
        return Err("Invalid JUCE XML length".into());
    }
    let doc = roxmltree::Document::parse(xml).map_err(|e| e.to_string())?;
    let node = doc
        .descendants()
        .find(|n| n.has_tag_name("IComponent"))
        .ok_or("Missing VST3 state")?;
    let encoded = node.text().ok_or("Empty VST3 state")?;
    let b = decode(encoded)?;
    if b.len() < 18
        || &b[8..12] != b"CEGP"
        || b[..4] != [0, 0, 0, 0]
        || u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize != b.len() - 8
    {
        return Err("Unsupported OPS7 state envelope".into());
    }
    let mut inner = String::new();
    flate2::read::ZlibDecoder::new(&b[16..])
        .take(32 * 1024 * 1024)
        .read_to_string(&mut inner)
        .map_err(|e| e.to_string())?;
    if inner.len() != u32::from_le_bytes(b[12..16].try_into().unwrap()) as usize {
        return Err("Invalid OPS7 state length".into());
    }
    let idoc =
        roxmltree::Document::parse(inner.trim_end_matches('\0')).map_err(|e| e.to_string())?;
    let root = idoc.root_element();
    if root.attribute("productID") != Some("1107")
        || root.attribute("productVersion") != Some("1132")
    {
        return Err("Master Tune adapter requires OPS7 1.132 (unrecognized state version)".into());
    }
    let setting = idoc
        .descendants()
        .find(|n| n.has_tag_name("Slot") && n.attribute("id") == Some("0"))
        .and_then(|n| {
            n.children()
                .find(|c| c.has_tag_name("Setting") && c.attribute("id") == Some("20"))
        })
        .ok_or("Master Tune setting missing")?;
    let range = setting.range();
    let start = range.start
        + inner[range.clone()]
            .find("value=\"")
            .ok_or("Unknown Master Tune layout")?
        + 7;
    let end = start
        + inner[start..]
            .find('"')
            .ok_or("Invalid Master Tune setting")?;
    let mut changed = inner.clone();
    changed.replace_range(
        start..end,
        &format!("{}", (cents / CENTS_PER_STEP).round() as i32),
    );
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(changed.as_bytes()).map_err(|e| e.to_string())?;
    let z = z.finish().map_err(|e| e.to_string())?;
    let mut data = vec![0; 4];
    data.extend_from_slice(&((z.len() + 8) as u32).to_le_bytes());
    data.extend_from_slice(b"CEGP");
    data.extend_from_slice(&(changed.len() as u32).to_le_bytes());
    data.extend_from_slice(&z);
    let start = xml.find(encoded).ok_or("Component text missing")?;
    let mut outer = xml.to_owned();
    outer.replace_range(start..start + encoded.len(), &encode(&data));
    let mut out = b"VC2!".to_vec();
    out.extend_from_slice(&(outer.len() as u32).to_le_bytes());
    out.extend_from_slice(outer.as_bytes());
    out.push(0);
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encoding_roundtrip() {
        for n in 0..100 {
            let b: Vec<_> = (0..n).map(|i| (i * 37) as u8).collect();
            assert_eq!(decode(&encode(&b)).unwrap(), b);
        }
    }
    #[test]
    fn native_steps() {
        assert!((quantized(10.) - 10.546875).abs() < 1e-6);
        assert_eq!(quantized(-10.), -quantized(10.));
        assert_eq!(quantized(0.), 0.);
    }
    #[test]
    fn rejects_invalid() {
        assert!(retune(b"not a state", 0.).is_err());
        assert!(decode("9999999999.A").is_err());
    }
}
