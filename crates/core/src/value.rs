//! Typed formatting / parsing of IO data items (big endian on the wire).

use anyhow::{anyhow, bail, Result};
use fieldlink_gsd::{DataItem, DataType};

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

pub fn parse_hex(s: &str) -> Result<Vec<u8>> {
    let clean: String = s.chars().filter(|c| !c.is_whitespace() && *c != ',' && *c != ':').collect();
    let clean = clean.trim_start_matches("0x");
    if clean.len() % 2 != 0 {
        bail!("hex string needs an even number of digits");
    }
    (0..clean.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).map_err(|e| anyhow!("{e}")))
        .collect()
}

/// Format the bytes of one data item.
pub fn format(item: &DataItem, b: &[u8]) -> String {
    let n = |k: usize| b.len() >= k;
    match item.data_type {
        DataType::Bool if n(1) => (b[0] != 0).to_string(),
        DataType::U8 if n(1) => {
            if item.use_as_bits {
                format!("{} (0b{:08b})", b[0], b[0])
            } else {
                b[0].to_string()
            }
        }
        DataType::I8 if n(1) => (b[0] as i8).to_string(),
        DataType::U16 if n(2) => u16::from_be_bytes([b[0], b[1]]).to_string(),
        DataType::I16 if n(2) => i16::from_be_bytes([b[0], b[1]]).to_string(),
        DataType::U32 if n(4) => u32::from_be_bytes(b[..4].try_into().unwrap()).to_string(),
        DataType::I32 if n(4) => i32::from_be_bytes(b[..4].try_into().unwrap()).to_string(),
        DataType::U64 if n(8) => u64::from_be_bytes(b[..8].try_into().unwrap()).to_string(),
        DataType::I64 if n(8) => i64::from_be_bytes(b[..8].try_into().unwrap()).to_string(),
        DataType::F32 if n(4) => format!("{:.4}", f32::from_be_bytes(b[..4].try_into().unwrap())),
        DataType::F64 if n(8) => format!("{:.6}", f64::from_be_bytes(b[..8].try_into().unwrap())),
        DataType::VisibleString => String::from_utf8_lossy(b).trim_end_matches('\0').to_string(),
        _ => hex(b),
    }
}

/// Numeric value of one data item, or of one bit of it (for trending).
/// None for strings and raw data.
pub fn to_f64(item: &DataItem, b: &[u8], bit: Option<u16>) -> Option<f64> {
    if let Some(bit) = bit {
        let byte = item.length.checked_sub(1 + bit as usize / 8)?;
        return Some(((b.get(byte)? >> (bit % 8)) & 1) as f64);
    }
    let n = |k: usize| b.len() >= k;
    Some(match item.data_type {
        DataType::Bool if n(1) => (b[0] != 0) as u8 as f64,
        DataType::U8 if n(1) => b[0] as f64,
        DataType::I8 if n(1) => b[0] as i8 as f64,
        DataType::U16 if n(2) => u16::from_be_bytes([b[0], b[1]]) as f64,
        DataType::I16 if n(2) => i16::from_be_bytes([b[0], b[1]]) as f64,
        DataType::U32 if n(4) => u32::from_be_bytes(b[..4].try_into().unwrap()) as f64,
        DataType::I32 if n(4) => i32::from_be_bytes(b[..4].try_into().unwrap()) as f64,
        DataType::U64 if n(8) => u64::from_be_bytes(b[..8].try_into().unwrap()) as f64,
        DataType::I64 if n(8) => i64::from_be_bytes(b[..8].try_into().unwrap()) as f64,
        DataType::F32 if n(4) => f32::from_be_bytes(b[..4].try_into().unwrap()) as f64,
        DataType::F64 if n(8) => f64::from_be_bytes(b[..8].try_into().unwrap()),
        _ => return None,
    })
}

/// Whether [`to_f64`] gives a value for this item.
pub fn is_numeric(item: &DataItem) -> bool {
    !matches!(item.data_type, DataType::OctetString | DataType::VisibleString | DataType::Raw)
}



/// Format a wall-clock time in the local time zone (chrono `strftime` syntax).
pub fn local_time_text(t: std::time::SystemTime, fmt: &str) -> String {
    chrono::DateTime::<chrono::Local>::from(t).format(fmt).to_string()
}
/// Quote a CSV field when it contains a comma, quote or line break.
pub fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}
fn int(s: &str) -> Result<i128> {
    let s = s.trim();
    let (neg, body) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let v = if let Some(h) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        i128::from_str_radix(h, 16)?
    } else if let Some(bits) = body.strip_prefix("0b") {
        i128::from_str_radix(bits, 2)?
    } else {
        body.parse::<i128>()?
    };
    Ok(if neg { -v } else { v })
}

fn range(v: i128, lo: i128, hi: i128) -> Result<i128> {
    if v < lo || v > hi {
        bail!("value {v} out of range {lo}..{hi}");
    }
    Ok(v)
}

/// Parse user text into the item's wire bytes.
pub fn parse(item: &DataItem, s: &str) -> Result<Vec<u8>> {
    let len = item.length;
    Ok(match item.data_type {
        DataType::Bool => {
            let v = match s.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "on" => 1,
                "0" | "false" | "off" => 0,
                _ => bail!("expected true/false"),
            };
            vec![v]
        }
        DataType::U8 => vec![range(int(s)?, 0, 0xFF)? as u8],
        DataType::I8 => vec![range(int(s)?, -128, 127)? as i8 as u8],
        DataType::U16 => (range(int(s)?, 0, 0xFFFF)? as u16).to_be_bytes().to_vec(),
        DataType::I16 => (range(int(s)?, i16::MIN as i128, i16::MAX as i128)? as i16).to_be_bytes().to_vec(),
        DataType::U32 => (range(int(s)?, 0, u32::MAX as i128)? as u32).to_be_bytes().to_vec(),
        DataType::I32 => (range(int(s)?, i32::MIN as i128, i32::MAX as i128)? as i32).to_be_bytes().to_vec(),
        DataType::U64 => (range(int(s)?, 0, u64::MAX as i128)? as u64).to_be_bytes().to_vec(),
        DataType::I64 => (range(int(s)?, i64::MIN as i128, i64::MAX as i128)? as i64).to_be_bytes().to_vec(),
        DataType::F32 => s.trim().parse::<f32>()?.to_be_bytes().to_vec(),
        DataType::F64 => s.trim().parse::<f64>()?.to_be_bytes().to_vec(),
        DataType::VisibleString => {
            let mut b = s.as_bytes().to_vec();
            if b.len() > len {
                bail!("text longer than {len} bytes");
            }
            b.resize(len, 0);
            b
        }
        DataType::OctetString | DataType::Raw => {
            let b = parse_hex(s)?;
            if b.len() != len {
                bail!("expected {len} hex bytes, got {}", b.len());
            }
            b
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn item(t: DataType, len: usize) -> DataItem {
        DataItem { name: String::new(), gsd_type: String::new(), data_type: t, length: len, use_as_bits: false, bits: vec![] }
    }
    #[test]
    fn roundtrip() {
        let i = item(DataType::I16, 2);
        assert_eq!(parse(&i, "-2").unwrap(), vec![0xFF, 0xFE]);
        assert_eq!(format(&i, &[0xFF, 0xFE]), "-2");
        let f = item(DataType::F32, 4);
        assert_eq!(format(&f, &parse(&f, "1.5").unwrap()), "1.5000");
        assert!(parse(&item(DataType::U8, 1), "256").is_err());
        assert_eq!(parse(&item(DataType::OctetString, 2), "0A 0b").unwrap(), vec![10, 11]);
    }
}
