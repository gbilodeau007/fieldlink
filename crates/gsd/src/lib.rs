//! Parser for GSDML device-description files (XML).
//!
//! Only the parts needed by an IO controller are extracted: device identity,
//! device access points (DAPs), modules, submodules, cyclic IO data layout and
//! parameter records with their default values.

use roxmltree::{Document, Node};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::path::Path;

#[derive(Debug)]
pub enum GsdError {
    Io(std::io::Error),
    Xml(roxmltree::Error),
    Invalid(String),
}

impl fmt::Display for GsdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GsdError::Io(e) => write!(f, "I/O error: {e}"),
            GsdError::Xml(e) => write!(f, "XML error: {e}"),
            GsdError::Invalid(s) => write!(f, "invalid GSDML: {s}"),
        }
    }
}
impl std::error::Error for GsdError {}
impl From<std::io::Error> for GsdError {
    fn from(e: std::io::Error) -> Self {
        GsdError::Io(e)
    }
}
impl From<roxmltree::Error> for GsdError {
    fn from(e: roxmltree::Error) -> Self {
        GsdError::Xml(e)
    }
}

pub type Result<T> = std::result::Result<T, GsdError>;

/// Scalar data type of an IO data item or parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DataType {
    Bool,
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F32,
    F64,
    OctetString,
    VisibleString,
    /// Anything else (compound / vendor types). Shown as raw hex.
    Raw,
}

impl DataType {
    pub fn from_gsd(name: &str) -> DataType {
        match name {
            "Boolean" => DataType::Bool,
            "Unsigned8" | "Unsigned8_S" | "Bit" | "BitArea" => DataType::U8,
            "Integer8" | "Integer8_S" => DataType::I8,
            "Unsigned16" | "Unsigned16_S" => DataType::U16,
            "Integer16" | "Integer16_S" => DataType::I16,
            "Unsigned32" => DataType::U32,
            "Integer32" => DataType::I32,
            "Unsigned64" => DataType::U64,
            "Integer64" => DataType::I64,
            "Float32" => DataType::F32,
            "Float64" => DataType::F64,
            "OctetString" | "OctetString_S" => DataType::OctetString,
            "VisibleString" => DataType::VisibleString,
            _ => DataType::Raw,
        }
    }

    /// Fixed size in bytes, if the type has one.
    pub fn fixed_size(self) -> Option<usize> {
        Some(match self {
            DataType::Bool | DataType::U8 | DataType::I8 => 1,
            DataType::U16 | DataType::I16 => 2,
            DataType::U32 | DataType::I32 | DataType::F32 => 4,
            DataType::U64 | DataType::I64 | DataType::F64 => 8,
            _ => return None,
        })
    }
}

/// Size in bytes of a GSDML data type name (including compound types).
pub fn gsd_type_size(name: &str) -> Option<usize> {
    if let Some(s) = DataType::from_gsd(name).fixed_size() {
        return Some(s);
    }
    Some(match name {
        "N2" | "V2" | "L2" | "R2" | "T2" | "D2" | "E2" | "X2" | "Unipolar2.16" => 2,
        "N4" | "T4" | "C4" | "X4" => 4,
        "Unsigned8+Unsigned8" => 2,
        "OctetString2+Unsigned8" | "Unsigned16+Unsigned8" => 3,
        "Float32+Unsigned8" | "Float32+Status8" => 5,
        "Float32+Float32" => 8,
        "F_MessageTrailer4Byte" => 4,
        "F_MessageTrailer5Byte" => 5,
        "TimeOfDay with date indication" | "TimeOfDay without date indication" => 6,
        "TimeDifference with date indication" | "TimeDifference without date indication" => 6,
        "Date" => 7,
        "TimeStampDifferenceShort" => 8,
        "TimeStamp" | "TimeStampDifference" => 12,
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BitDef {
    pub bit_offset: u16,
    pub name: String,
}

/// One element of cyclic IO data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DataItem {
    pub name: String,
    pub gsd_type: String,
    pub data_type: DataType,
    pub length: usize,
    pub use_as_bits: bool,
    pub bits: Vec<BitDef>,
}

/// A configurable field inside a parameter record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParamRef {
    pub name: String,
    pub gsd_type: String,
    pub byte_offset: usize,
    pub bit_offset: u8,
    pub bit_length: u8,
    pub default_value: String,
    pub allowed_values: String,
    pub changeable: bool,
    pub visible: bool,
    /// Named values from the referenced `ValueItem` (for drop-down lists).
    #[serde(default)]
    pub value_items: Vec<ValueItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValueItem {
    pub value: f64,
    pub text: String,
}

impl ParamRef {
    pub fn is_float(&self) -> bool {
        matches!(DataType::from_gsd(&self.gsd_type), DataType::F32 | DataType::F64)
    }

    pub fn is_bit(&self) -> bool {
        self.gsd_type == "Bit"
    }

    pub fn default(&self) -> f64 {
        parse_value(&self.default_value)
    }

    /// Value range given by the data type (and bit length).
    pub fn type_range(&self) -> (f64, f64) {
        match self.gsd_type.as_str() {
            "Bit" => (0.0, 1.0),
            "BitArea" => (0.0, ((1u64 << self.bit_length.clamp(1, 32)) - 1) as f64),
            t => match DataType::from_gsd(t) {
                DataType::Bool => (0.0, 1.0),
                DataType::U8 => (0.0, u8::MAX as f64),
                DataType::I8 => (i8::MIN as f64, i8::MAX as f64),
                DataType::U16 => (0.0, u16::MAX as f64),
                DataType::I16 => (i16::MIN as f64, i16::MAX as f64),
                DataType::U32 => (0.0, u32::MAX as f64),
                DataType::I32 => (i32::MIN as f64, i32::MAX as f64),
                DataType::U64 => (0.0, u64::MAX as f64),
                DataType::I64 => (i64::MIN as f64, i64::MAX as f64),
                _ => (f64::MIN, f64::MAX),
            },
        }
    }

    /// `AllowedValues` as inclusive ranges, e.g. `"0..10 20"` -> `[(0,10),(20,20)]`.
    /// Empty when unrestricted.
    pub fn allowed_ranges(&self) -> Vec<(f64, f64)> {
        let mut out = Vec::new();
        for tok in self.allowed_values.split_whitespace() {
            if let Some((a, b)) = tok.split_once("..") {
                if let (Some(a), Some(b)) = (parse_value_opt(a), parse_value_opt(b)) {
                    out.push((a, b));
                }
            } else if let Some(v) = parse_value_opt(tok) {
                out.push((v, v));
            }
        }
        out
    }

    /// Checks a value against the type range and `AllowedValues`.
    pub fn check(&self, v: f64) -> Result<()> {
        let (lo, hi) = self.type_range();
        if v < lo || v > hi {
            return Err(GsdError::Invalid(format!("{v} outside {lo}..{hi}")));
        }
        if !self.is_float() && v.fract() != 0.0 {
            return Err(GsdError::Invalid(format!("{v} is not an integer")));
        }
        let allowed = self.allowed_ranges();
        if !allowed.is_empty() && !allowed.iter().any(|(a, b)| v >= *a && v <= *b) {
            return Err(GsdError::Invalid(format!("{v} not in allowed values {}", self.allowed_values)));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParamRecord {
    pub index: u16,
    pub length: usize,
    pub transfer_sequence: u16,
    pub name: String,
    /// Bytes from `<Const>` elements laid over zeros.
    pub const_data: Vec<u8>,
    pub refs: Vec<ParamRef>,
}

impl ParamRecord {
    /// Record content using the default value of every `<Ref>`.
    pub fn default_bytes(&self) -> Vec<u8> {
        let mut b = self.const_data.clone();
        b.resize(self.length, 0);
        for r in &self.refs {
            let v = parse_value(&r.default_value);
            write_ref(&mut b, r, v);
        }
        b
    }
}

fn parse_value(s: &str) -> f64 {
    parse_value_opt(s).unwrap_or(0.0)
}

/// Parse decimal, hex (`0x..`), negative or floating point numbers.
pub fn parse_value_opt(s: &str) -> Option<f64> {
    let s = s.trim();
    if let Some(n) = parse_num(s) {
        return Some(n as f64);
    }
    if let Some(n) = s.strip_prefix('-').and_then(parse_num) {
        return Some(-(n as f64));
    }
    s.parse::<f64>().ok()
}

/// Decode one `<Ref>` value from a record buffer (inverse of [`write_ref`]).
pub fn read_ref(buf: &[u8], r: &ParamRef) -> f64 {
    let off = r.byte_offset;
    match r.gsd_type.as_str() {
        "Bit" | "BitArea" => {
            let len = if r.gsd_type == "Bit" { 1 } else { r.bit_length.max(1) } as u32;
            let nbytes = (r.bit_offset as u32 + len).div_ceil(8) as usize;
            if off + 1 < nbytes || off >= buf.len() {
                return 0.0;
            }
            let mut word: u64 = 0;
            for &x in &buf[off + 1 - nbytes..=off] {
                word = (word << 8) | x as u64;
            }
            ((word >> r.bit_offset) & ((1u64 << len) - 1)) as f64
        }
        t => {
            let dt = DataType::from_gsd(t);
            let Some(n) = dt.fixed_size() else { return 0.0 };
            let Some(b) = buf.get(off..off + n) else { return 0.0 };
            match dt {
                DataType::Bool | DataType::U8 => b[0] as f64,
                DataType::I8 => b[0] as i8 as f64,
                DataType::U16 => u16::from_be_bytes([b[0], b[1]]) as f64,
                DataType::I16 => i16::from_be_bytes([b[0], b[1]]) as f64,
                DataType::U32 => u32::from_be_bytes(b.try_into().unwrap()) as f64,
                DataType::I32 => i32::from_be_bytes(b.try_into().unwrap()) as f64,
                DataType::U64 => u64::from_be_bytes(b.try_into().unwrap()) as f64,
                DataType::I64 => i64::from_be_bytes(b.try_into().unwrap()) as f64,
                DataType::F32 => f32::from_be_bytes(b.try_into().unwrap()) as f64,
                DataType::F64 => f64::from_be_bytes(b.try_into().unwrap()),
                _ => 0.0,
            }
        }
    }
}

/// Encode one `<Ref>` value into a record buffer (big endian).
pub fn write_ref(buf: &mut [u8], r: &ParamRef, value: f64) {
    let off = r.byte_offset;
    match r.gsd_type.as_str() {
        "Bit" | "BitArea" => {
            let len = if r.gsd_type == "Bit" { 1 } else { r.bit_length.max(1) } as u32;
            let total_bits = r.bit_offset as u32 + len;
            let nbytes = total_bits.div_ceil(8) as usize;
            if off + 1 < nbytes || off >= buf.len() {
                return;
            }
            // The field may extend into preceding (more significant) bytes.
            let start = off + 1 - nbytes;
            let mut word: u64 = 0;
            for &x in &buf[start..=off] {
                word = (word << 8) | x as u64;
            }
            let mask = ((1u64 << len) - 1) << r.bit_offset;
            word = (word & !mask) | (((value as i64 as u64) << r.bit_offset) & mask);
            for i in 0..nbytes {
                buf[off - i] = (word >> (8 * i)) as u8;
            }
        }
        t => {
            let bytes: Vec<u8> = match DataType::from_gsd(t) {
                DataType::Bool | DataType::U8 | DataType::I8 => vec![value as i64 as u8],
                DataType::U16 | DataType::I16 => (value as i64 as u16).to_be_bytes().to_vec(),
                DataType::U32 | DataType::I32 => (value as i64 as u32).to_be_bytes().to_vec(),
                DataType::U64 | DataType::I64 => (value as i64 as u64).to_be_bytes().to_vec(),
                DataType::F32 => (value as f32).to_be_bytes().to_vec(),
                DataType::F64 => value.to_be_bytes().to_vec(),
                _ => return,
            };
            if off + bytes.len() <= buf.len() {
                buf[off..off + bytes.len()].copy_from_slice(&bytes);
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmoduleDef {
    pub id: String,
    pub name: String,
    pub ident: u32,
    /// Application process identifier: 0, or a profile API such as 0x3A00 (drives).
    #[serde(default)]
    pub api: u32,
    /// PROFIsafe submodule: needs F-parameters, which are not supported.
    #[serde(default)]
    pub profisafe: bool,
    /// Subslot the submodule is fixed in (1 if not specified).
    pub subslot: u16,
    pub inputs: Vec<DataItem>,
    pub outputs: Vec<DataItem>,
    pub records: Vec<ParamRecord>,
}

impl SubmoduleDef {
    pub fn input_len(&self) -> usize {
        self.inputs.iter().map(|d| d.length).sum()
    }
    pub fn output_len(&self) -> usize {
        self.outputs.iter().map(|d| d.length).sum()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleRef {
    pub target: String,
    pub allowed_in_slots: Vec<u16>,
    pub used_in_slots: Vec<u16>,
    pub fixed_in_slots: Vec<u16>,
}

/// A submodule that can be plugged into a subslot of a module (UseableSubmodules).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmoduleRef {
    pub target: String,
    pub allowed_in_subslots: Vec<u16>,
    /// Plugged by default in these subslots (UsedInSubslots).
    pub used_in_subslots: Vec<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dap {
    pub id: String,
    pub name: String,
    pub info: String,
    pub module_ident: u32,
    pub physical_slots: Vec<u16>,
    pub fixed_in_slot: u16,
    pub dns_name: String,
    pub min_device_interval: u16,
    /// Virtual + system-defined (interface / port) submodules.
    pub submodules: Vec<SubmoduleDef>,
    pub useable_modules: Vec<ModuleRef>,
}

impl Dap {
    pub fn module_ref(&self, module_id: &str) -> Option<&ModuleRef> {
        self.useable_modules.iter().find(|m| m.target == module_id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Module {
    pub id: String,
    pub name: String,
    pub info: String,
    pub module_ident: u32,
    pub submodules: Vec<SubmoduleDef>,
    /// Submodules the user chooses per subslot (not fixed in place), e.g. drive telegrams.
    #[serde(default)]
    pub selectable: Vec<SubmoduleRef>,
}

impl Module {
    /// Subslots that take a user-chosen submodule, in order.
    pub fn selectable_subslots(&self) -> Vec<u16> {
        let mut v: Vec<u16> = self.selectable.iter().flat_map(|r| r.allowed_in_subslots.iter().copied()).collect();
        v.retain(|s| !self.submodules.iter().any(|f| f.subslot == *s));
        v.sort();
        v.dedup();
        v
    }
    /// Submodule ids allowed in a subslot.
    pub fn allowed_in(&self, subslot: u16) -> Vec<&str> {
        self.selectable.iter().filter(|r| r.allowed_in_subslots.contains(&subslot)).map(|r| r.target.as_str()).collect()
    }
    pub fn input_len(&self) -> usize {
        self.submodules.iter().map(|s| s.input_len()).sum()
    }
    pub fn output_len(&self) -> usize {
        self.submodules.iter().map(|s| s.output_len()).sum()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GsdFile {
    pub file_name: String,
    pub vendor_id: u16,
    pub device_id: u16,
    pub vendor_name: String,
    pub family: String,
    pub info: String,
    pub daps: Vec<Dap>,
    pub modules: Vec<Module>,
    /// Pluggable submodule definitions (SubmoduleList), for [`Module::selectable`].
    #[serde(default)]
    pub submodules: Vec<SubmoduleDef>,
}

impl GsdFile {
    pub fn load(path: &Path) -> Result<GsdFile> {
        let bytes = std::fs::read(path)?;
        let text = decode_text(&bytes)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self::parse(&text, &name)
    }

    pub fn parse(xml: &str, file_name: &str) -> Result<GsdFile> {
        let xml = xml.trim_start_matches('\u{feff}');
        let opts = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
        let doc = Document::parse_with_options(xml, opts)?;
        let texts = Texts::collect(&doc);

        let ident = desc(&doc, "DeviceIdentity")
            .ok_or_else(|| GsdError::Invalid("missing DeviceIdentity".into()))?;
        let vendor_id = attr_num(ident, "VendorID").unwrap_or(0) as u16;
        let device_id = attr_num(ident, "DeviceID").unwrap_or(0) as u16;
        let vendor_name = child(ident, "VendorName")
            .and_then(|n| n.attribute("Value"))
            .unwrap_or("")
            .to_string();
        let info = child(ident, "InfoText").map(|n| texts.of(n)).unwrap_or_default();
        let family = desc(&doc, "Family")
            .map(|n| {
                format!(
                    "{} / {}",
                    n.attribute("MainFamily").unwrap_or(""),
                    n.attribute("ProductFamily").unwrap_or("")
                )
            })
            .unwrap_or_default();

        // Shared submodule pool (GSDML >= 2.3).
        let mut pool: HashMap<String, SubmoduleDef> = HashMap::new();
        if let Some(list) = desc(&doc, "SubmoduleList") {
            for n in children(list, "SubmoduleItem") {
                let s = parse_submodule(n, &texts);
                pool.insert(s.id.clone(), s);
            }
        }

        let mut daps = Vec::new();
        if let Some(list) = desc(&doc, "DeviceAccessPointList") {
            for n in children(list, "DeviceAccessPointItem") {
                daps.push(parse_dap(n, &texts, &pool));
            }
        }
        if daps.is_empty() {
            return Err(GsdError::Invalid("no DeviceAccessPointItem".into()));
        }

        let mut modules = Vec::new();
        if let Some(list) = desc(&doc, "ModuleList") {
            for n in children(list, "ModuleItem") {
                modules.push(Module {
                    id: n.attribute("ID").unwrap_or("").to_string(),
                    name: module_name(n, &texts),
                    info: module_info(n, &texts),
                    module_ident: attr_num(n, "ModuleIdentNumber").unwrap_or(0) as u32,
                    submodules: parse_submodule_set(n, &texts, &pool),
                    selectable: parse_selectable(n),
                });
            }
        }

        Ok(GsdFile {
            file_name: file_name.to_string(),
            vendor_id,
            device_id,
            vendor_name,
            family,
            info,
            daps,
            modules,
            submodules: {
                let mut v: Vec<SubmoduleDef> = pool.into_values().collect();
                v.sort_by(|a, b| a.id.cmp(&b.id));
                v
            },
        })
    }

    pub fn dap(&self, id: &str) -> Option<&Dap> {
        self.daps.iter().find(|d| d.id == id)
    }
    pub fn module(&self, id: &str) -> Option<&Module> {
        self.modules.iter().find(|m| m.id == id)
    }
    /// A pluggable submodule definition by id.
    pub fn submodule(&self, id: &str) -> Option<&SubmoduleDef> {
        self.submodules.iter().find(|s| s.id == id)
    }
}

fn decode_text(bytes: &[u8]) -> Result<String> {
    // UTF-16 with BOM
    if bytes.len() >= 2 && (bytes[..2] == [0xFF, 0xFE] || bytes[..2] == [0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
            .collect();
        return String::from_utf16(&units).map_err(|e| GsdError::Invalid(e.to_string()));
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok(s.to_string()),
        // Fallback: treat as Latin-1.
        Err(_) => Ok(bytes.iter().map(|&b| b as char).collect()),
    }
}

/// External texts plus value lists (`ValueList/ValueItem`), shared by all parsers.
struct Texts(HashMap<String, String>, HashMap<String, Vec<ValueItem>>);

impl Texts {
    fn collect(doc: &Document) -> Texts {
        let mut map = HashMap::new();
        if let Some(lang) = desc(doc, "PrimaryLanguage") {
            for t in children(lang, "Text") {
                if let (Some(id), Some(v)) = (t.attribute("TextId"), t.attribute("Value")) {
                    map.insert(id.to_string(), v.to_string());
                }
            }
        }
        let mut t = Texts(map, HashMap::new());
        let mut values = HashMap::new();
        if let Some(vl) = desc(doc, "ValueList") {
            for item in children(vl, "ValueItem") {
                let Some(id) = item.attribute("ID") else { continue };
                let assigns: Vec<ValueItem> = item
                    .descendants()
                    .filter(|n| is(n, "Assign"))
                    .filter_map(|a| {
                        let v = parse_value_opt(a.attribute("Content")?)?;
                        Some(ValueItem { value: v, text: t.of(a) })
                    })
                    .collect();
                values.insert(id.to_string(), assigns);
            }
        }
        t.1 = values;
        t
    }
    /// Text referenced by the `TextId` attribute of `n`.
    fn of(&self, n: Node) -> String {
        n.attribute("TextId")
            .map(|id| self.0.get(id).cloned().unwrap_or_else(|| id.to_string()))
            .unwrap_or_default()
    }
}

fn is(n: &Node, name: &str) -> bool {
    n.is_element() && n.tag_name().name() == name
}
fn desc<'a>(doc: &'a Document, name: &str) -> Option<Node<'a, 'a>> {
    doc.descendants().find(|n| is(n, name))
}
fn child<'a>(n: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    n.children().find(|c| is(c, name))
}
fn children<'a>(n: Node<'a, 'a>, name: &'a str) -> impl Iterator<Item = Node<'a, 'a>> + 'a {
    n.children().filter(move |c| is(c, name))
}

pub fn parse_num(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else {
        s.parse().ok()
    }
}

fn attr_num(n: Node, a: &str) -> Option<u64> {
    n.attribute(a).and_then(parse_num)
}

/// Parse lists like `"0..8"`, `"1 2 3"`, `"1..3 7"`.
pub fn parse_list(s: &str) -> Vec<u16> {
    let mut out = Vec::new();
    for tok in s.split_whitespace() {
        if let Some((a, b)) = tok.split_once("..") {
            if let (Some(a), Some(b)) = (parse_num(a), parse_num(b)) {
                for v in a..=b.min(a + 0xFFFF) {
                    out.push(v as u16);
                }
            }
        } else if let Some(v) = parse_num(tok) {
            out.push(v as u16);
        }
    }
    out
}

fn module_name(n: Node, texts: &Texts) -> String {
    child(n, "ModuleInfo")
        .and_then(|mi| child(mi, "Name"))
        .map(|x| texts.of(x))
        .unwrap_or_else(|| n.attribute("ID").unwrap_or("").to_string())
}
fn module_info(n: Node, texts: &Texts) -> String {
    child(n, "ModuleInfo")
        .and_then(|mi| child(mi, "InfoText"))
        .map(|x| texts.of(x))
        .unwrap_or_default()
}

fn parse_dap(n: Node, texts: &Texts, pool: &HashMap<String, SubmoduleDef>) -> Dap {
    let mut submodules = parse_submodule_set(n, texts, pool);
    if let Some(sys) = child(n, "SystemDefinedSubmoduleList") {
        for s in sys.children().filter(|c| is(c, "InterfaceSubmoduleItem") || is(c, "PortSubmoduleItem")) {
            let mut def = parse_submodule(s, texts);
            def.subslot = attr_num(s, "SubslotNumber").unwrap_or(0x8000) as u16;
            if def.name.is_empty() {
                def.name = if is(&s, "InterfaceSubmoduleItem") { "Interface".into() } else { format!("Port {}", def.subslot & 0xFF) };
            }
            // Interface / port parameter records (PDev) are not written in this version.
            def.records.clear();
            submodules.push(def);
        }
    }
    let mut useable = Vec::new();
    if let Some(um) = child(n, "UseableModules") {
        for r in children(um, "ModuleItemRef") {
            useable.push(ModuleRef {
                target: r.attribute("ModuleItemTarget").unwrap_or("").to_string(),
                allowed_in_slots: parse_list(r.attribute("AllowedInSlots").unwrap_or("")),
                used_in_slots: parse_list(r.attribute("UsedInSlots").unwrap_or("")),
                fixed_in_slots: parse_list(r.attribute("FixedInSlots").unwrap_or("")),
            });
        }
    }
    Dap {
        id: n.attribute("ID").unwrap_or("").to_string(),
        name: module_name(n, texts),
        info: module_info(n, texts),
        module_ident: attr_num(n, "ModuleIdentNumber").unwrap_or(0) as u32,
        physical_slots: parse_list(n.attribute("PhysicalSlots").unwrap_or("0")),
        fixed_in_slot: parse_list(n.attribute("FixedInSlots").unwrap_or("0")).first().copied().unwrap_or(0),
        dns_name: n.attribute("DNS_CompatibleName").unwrap_or("").to_string(),
        min_device_interval: attr_num(n, "MinDeviceInterval").unwrap_or(32) as u16,
        submodules,
        useable_modules: useable,
    }
}

/// Submodules of a module or DAP: virtual ones plus fixed pluggable ones.
fn parse_submodule_set(n: Node, texts: &Texts, pool: &HashMap<String, SubmoduleDef>) -> Vec<SubmoduleDef> {
    let mut subs = Vec::new();
    if let Some(list) = child(n, "VirtualSubmoduleList") {
        for s in children(list, "VirtualSubmoduleItem") {
            subs.push(parse_submodule(s, texts));
        }
    }
    if let Some(us) = child(n, "UseableSubmodules") {
        for r in children(us, "SubmoduleItemRef") {
            let target = r.attribute("SubmoduleItemTarget").unwrap_or("");
            let fixed = parse_list(r.attribute("FixedInSubslots").unwrap_or(""));
            if let Some(def) = pool.get(target) {
                for ss in fixed {
                    let mut d = def.clone();
                    d.subslot = ss;
                    subs.push(d);
                }
            }
        }
    }
    subs.sort_by_key(|s| s.subslot);
    subs
}

/// UseableSubmodules entries that are not fixed in a subslot.
fn parse_selectable(n: Node) -> Vec<SubmoduleRef> {
    let Some(us) = child(n, "UseableSubmodules") else { return vec![] };
    children(us, "SubmoduleItemRef")
        .filter(|r| r.attribute("FixedInSubslots").is_none())
        .map(|r| SubmoduleRef {
            target: r.attribute("SubmoduleItemTarget").unwrap_or("").to_string(),
            allowed_in_subslots: parse_list(r.attribute("AllowedInSubslots").unwrap_or("")),
            used_in_subslots: parse_list(r.attribute("UsedInSubslots").unwrap_or("")),
        })
        .collect()
}

fn parse_submodule(n: Node, texts: &Texts) -> SubmoduleDef {
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();
    if let Some(io) = child(n, "IOData") {
        if let Some(i) = child(io, "Input") {
            inputs = children(i, "DataItem").map(|d| parse_data_item(d, texts)).collect();
        }
        if let Some(o) = child(io, "Output") {
            outputs = children(o, "DataItem").map(|d| parse_data_item(d, texts)).collect();
        }
    }
    let mut records = Vec::new();
    if let Some(rl) = child(n, "RecordDataList") {
        for r in children(rl, "ParameterRecordDataItem") {
            records.push(parse_record(r, texts));
        }
    }
    records.sort_by_key(|r| r.transfer_sequence);
    SubmoduleDef {
        id: n.attribute("ID").unwrap_or("").to_string(),
        name: child(n, "ModuleInfo")
            .and_then(|mi| child(mi, "Name"))
            .map(|x| texts.of(x))
            .unwrap_or_default(),
        ident: attr_num(n, "SubmoduleIdentNumber").unwrap_or(0) as u32,
        api: attr_num(n, "API").unwrap_or(0) as u32,
        profisafe: matches!(n.attribute("PROFIsafeSupported"), Some("true" | "1")),
        subslot: parse_list(n.attribute("FixedInSubslots").unwrap_or("1")).first().copied().unwrap_or(1),
        inputs,
        outputs,
        records,
    }
}

fn parse_data_item(n: Node, texts: &Texts) -> DataItem {
    let gsd_type = n.attribute("DataType").unwrap_or("Unsigned8").to_string();
    let length = attr_num(n, "Length")
        .map(|v| v as usize)
        .or_else(|| gsd_type_size(&gsd_type))
        .unwrap_or(1);
    let bits = children(n, "BitDataItem")
        .map(|b| BitDef {
            bit_offset: attr_num(b, "BitOffset").unwrap_or(0) as u16,
            name: texts.of(b),
        })
        .collect();
    DataItem {
        name: texts.of(n),
        data_type: DataType::from_gsd(&gsd_type),
        gsd_type,
        length,
        use_as_bits: n.attribute("UseAsBits") == Some("true"),
        bits,
    }
}

fn parse_record(n: Node, texts: &Texts) -> ParamRecord {
    let length = attr_num(n, "Length").unwrap_or(0) as usize;
    let mut const_data = vec![0u8; length];
    for c in children(n, "Const") {
        let off = attr_num(c, "ByteOffset").unwrap_or(0) as usize;
        let data: Vec<u8> = c
            .attribute("Data")
            .unwrap_or("")
            .split(',')
            .filter_map(|t| parse_num(t).map(|v| v as u8))
            .collect();
        if off + data.len() > const_data.len() {
            const_data.resize(off + data.len(), 0);
        }
        const_data[off..off + data.len()].copy_from_slice(&data);
    }
    let refs = children(n, "Ref")
        .map(|r| {
            let mut p = ParamRef {
                name: texts.of(r),
                gsd_type: r.attribute("DataType").unwrap_or("Unsigned8").to_string(),
                byte_offset: attr_num(r, "ByteOffset").unwrap_or(0) as usize,
                bit_offset: attr_num(r, "BitOffset").unwrap_or(0) as u8,
                bit_length: attr_num(r, "BitLength").unwrap_or(1) as u8,
                default_value: r.attribute("DefaultValue").unwrap_or("0").to_string(),
                allowed_values: r.attribute("AllowedValues").unwrap_or("").to_string(),
                changeable: r.attribute("Changeable") != Some("false"),
                visible: r.attribute("Visible") != Some("false"),
                value_items: vec![],
            };
            if let Some(items) = r.attribute("ValueItemTarget").and_then(|id| texts.1.get(id)) {
                let allowed = p.allowed_ranges();
                p.value_items = items
                    .iter()
                    .filter(|i| allowed.is_empty() || allowed.iter().any(|(a, b)| i.value >= *a && i.value <= *b))
                    .cloned()
                    .collect();
            }
            p
        })
        .collect();
    ParamRecord {
        index: attr_num(n, "Index").unwrap_or(0) as u16,
        length,
        transfer_sequence: attr_num(n, "TransferSequence").unwrap_or(0) as u16,
        name: child(n, "Name").map(|x| texts.of(x)).unwrap_or_default(),
        const_data,
        refs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists() {
        assert_eq!(parse_list("0..3"), vec![0, 1, 2, 3]);
        assert_eq!(parse_list("1 4..5"), vec![1, 4, 5]);
        assert_eq!(parse_num("0x2A"), Some(42));
    }

    #[test]
    fn bit_refs() {
        let mut b = vec![0u8; 2];
        let r = ParamRef {
            name: String::new(),
            gsd_type: "BitArea".into(),
            byte_offset: 1,
            bit_offset: 2,
            bit_length: 3,
            default_value: "5".into(),
            allowed_values: String::new(),
            changeable: true,
            visible: true,
            value_items: vec![],
        };
        write_ref(&mut b, &r, 5.0);
        assert_eq!(b, vec![0, 0b0001_0100]);
        assert_eq!(read_ref(&b, &r), 5.0);
        assert!(r.check(7.0).is_ok());
        assert!(r.check(8.0).is_err());
    }

    #[test]
    fn sample_file() {
        let xml = include_str!("../../../samples/GSDML-V2.35-FieldLink-SimDevice-20261217.xml");
        let g = GsdFile::parse(xml, "sample.xml").unwrap();
        assert_eq!(g.vendor_id, 0xFFF0);
        assert_eq!(g.daps.len(), 1);
        let dap = &g.daps[0];
        assert!(dap.submodules.iter().any(|s| s.subslot == 0x8000));
        let m = g.module("IDM_DI16").unwrap();
        assert_eq!(m.input_len(), 2);
        let ao = g.module("IDM_AO4").unwrap();
        assert_eq!(ao.output_len(), 8);
        let rec = &ao.submodules[0].records[0];
        assert_eq!(rec.default_bytes(), vec![0x01, 0x00, 0x03]);
        assert_eq!(rec.refs[1].value_items.len(), 4);
        assert_eq!(rec.refs[1].value_items[3].text, "4..20 mA");
        let scale = &ao.submodules[0].records[1];
        let b = scale.default_bytes();
        assert_eq!(read_ref(&b, &scale.refs[0]), 1.0);
        assert_eq!(read_ref(&b, &scale.refs[1]), -5.0);
        let di = &g.module("IDM_DI16").unwrap().submodules[0].records[0];
        // filter 3, wire-break bit 0 = 1, edge (bits 4..6) = 2
        assert_eq!(di.default_bytes(), vec![0x00, 0x03, 0b0010_0001]);
    }
}
