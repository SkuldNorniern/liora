//! Decoding of WebAssembly binary modules into [`Module`].
//!
//! The decoder checks the binary format (magic, version, section order and
//! sizes, LEB128 encodings, counts). Type checking of function bodies happens
//! when a module is validated and compiled, in the interpreter's own pass.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValType {
    I32,
    I64,
    F32,
    F64,
    FuncRef,
    ExternRef,
}

impl ValType {
    fn from_byte(byte: u8) -> Option<ValType> {
        Some(match byte {
            0x7f => ValType::I32,
            0x7e => ValType::I64,
            0x7d => ValType::F32,
            0x7c => ValType::F64,
            0x70 => ValType::FuncRef,
            0x6f => ValType::ExternRef,
            _ => return None,
        })
    }

    fn is_ref(self) -> bool {
        matches!(self, ValType::FuncRef | ValType::ExternRef)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuncType {
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub min: u32,
    pub max: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableType {
    pub elem: ValType,
    pub limits: Limits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlobalType {
    pub ty: ValType,
    pub mutable: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ImportDesc {
    Func(u32),
    Table(TableType),
    Memory(Limits),
    Global(GlobalType),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Import {
    pub module: String,
    pub name: String,
    pub desc: ImportDesc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    Func,
    Table,
    Memory,
    Global,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Export {
    pub name: String,
    pub kind: ExportKind,
    pub index: u32,
}

/// A constant expression: the initializers of globals, offsets, and
/// element items. The MVP forms plus `ref.null`, `ref.func`, and
/// `global.get` of an imported global.
#[derive(Debug, Clone, PartialEq)]
pub enum ConstOp {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
    RefNull(ValType),
    RefFunc(u32),
    GlobalGet(u32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Global {
    pub ty: GlobalType,
    pub init: ConstOp,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ElemMode {
    Passive,
    Active { table: u32, offset: ConstOp },
    Declarative,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Elem {
    pub ty: ValType,
    pub items: Vec<ConstOp>,
    pub mode: ElemMode,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DataMode {
    Passive,
    Active { memory: u32, offset: ConstOp },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Data {
    pub mode: DataMode,
    pub bytes: Vec<u8>,
}

/// A function body as found in the binary: its declared locals (already
/// expanded to one type per local) and the raw expression bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct Code {
    pub locals: Vec<ValType>,
    pub body: std::ops::Range<usize>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Module {
    pub types: Vec<FuncType>,
    pub imports: Vec<Import>,
    /// Type index of each defined (non-imported) function.
    pub funcs: Vec<u32>,
    pub tables: Vec<TableType>,
    pub memories: Vec<Limits>,
    pub globals: Vec<Global>,
    pub exports: Vec<Export>,
    pub start: Option<u32>,
    pub elems: Vec<Elem>,
    pub datas: Vec<Data>,
    pub codes: Vec<Code>,
    /// The module's bytes, which `Code::body` ranges index.
    pub bytes: Vec<u8>,
    pub custom: Vec<(String, Vec<u8>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    pub message: String,
    pub offset: usize,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (at byte {})", self.message, self.offset)
    }
}

type Result<T> = std::result::Result<T, DecodeError>;

/// A cursor over the module bytes with the LEB128 and vector readers the
/// binary format uses.
pub struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
    end: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Reader { bytes, pos: 0, end: bytes.len() }
    }

    fn sub(bytes: &'a [u8], pos: usize, end: usize) -> Self {
        Reader { bytes, pos, end }
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn at_end(&self) -> bool {
        self.pos >= self.end
    }

    fn fail<T>(&self, message: impl Into<String>) -> Result<T> {
        Err(DecodeError { message: message.into(), offset: self.pos })
    }

    pub fn byte(&mut self) -> Result<u8> {
        if self.pos >= self.end {
            return self.fail("unexpected end of input");
        }
        let b = self.bytes[self.pos];
        self.pos += 1;
        Ok(b)
    }

    fn bytes_exact(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.end - self.pos {
            return self.fail("unexpected end of input");
        }
        let slice = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    /// Unsigned LEB128 of at most `bits` bits.
    pub fn u_leb(&mut self, bits: u32) -> Result<u64> {
        let mut result: u64 = 0;
        let mut shift = 0u32;
        let max_bytes = bits.div_ceil(7);
        for i in 0..max_bytes {
            let b = self.byte()?;
            let payload = (b & 0x7f) as u64;
            if i == max_bytes - 1 {
                // The last byte may only use the bits left in the width.
                let used = bits - 7 * (max_bytes - 1);
                if used < 7 && (payload >> used) != 0 {
                    return self.fail("integer too large");
                }
                if b & 0x80 != 0 {
                    return self.fail("integer representation too long");
                }
            }
            result |= payload << shift;
            shift += 7;
            if b & 0x80 == 0 {
                return Ok(result);
            }
        }
        self.fail("integer representation too long")
    }

    /// Signed LEB128 of at most `bits` bits.
    pub fn s_leb(&mut self, bits: u32) -> Result<i64> {
        let mut result: i64 = 0;
        let mut shift = 0u32;
        let max_bytes = bits.div_ceil(7);
        for i in 0..max_bytes {
            let b = self.byte()?;
            let payload = (b & 0x7f) as i64;
            if i == max_bytes - 1 {
                let used = bits - 7 * (max_bytes - 1);
                if used < 7 {
                    // The bits above `used` must all equal the sign bit.
                    let sign = (payload >> (used - 1)) & 1;
                    let high = payload >> used;
                    let expected = if sign == 1 { (1i64 << (7 - used)) - 1 } else { 0 };
                    if high != expected {
                        return self.fail("integer too large");
                    }
                }
                if b & 0x80 != 0 {
                    return self.fail("integer representation too long");
                }
            }
            result |= payload << shift;
            shift += 7;
            if b & 0x80 == 0 {
                if shift < 64 && (b & 0x40) != 0 {
                    result |= -1i64 << shift;
                }
                return Ok(result);
            }
        }
        self.fail("integer representation too long")
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(self.u_leb(32)? as u32)
    }

    pub fn i32(&mut self) -> Result<i32> {
        Ok(self.s_leb(32)? as i32)
    }

    pub fn i64(&mut self) -> Result<i64> {
        self.s_leb(64)
    }

    pub fn f32_bits(&mut self) -> Result<u32> {
        let b = self.bytes_exact(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn f64_bits(&mut self) -> Result<u64> {
        let b = self.bytes_exact(8)?;
        let mut arr = [0u8; 8];
        arr.copy_from_slice(b);
        Ok(u64::from_le_bytes(arr))
    }

    fn name(&mut self) -> Result<String> {
        let len = self.u32()? as usize;
        let raw = self.bytes_exact(len)?;
        match std::str::from_utf8(raw) {
            Ok(s) => Ok(s.to_string()),
            Err(_) => self.fail("malformed UTF-8 encoding"),
        }
    }

    fn val_type(&mut self) -> Result<ValType> {
        let b = self.byte()?;
        match ValType::from_byte(b) {
            Some(t) => Ok(t),
            None => self.fail(format!("invalid value type 0x{b:02x}")),
        }
    }

    fn ref_type(&mut self) -> Result<ValType> {
        let t = self.val_type()?;
        if !t.is_ref() {
            return self.fail("malformed reference type");
        }
        Ok(t)
    }

    fn limits(&mut self) -> Result<Limits> {
        match self.byte()? {
            0x00 => Ok(Limits { min: self.u32()?, max: None }),
            0x01 => {
                let min = self.u32()?;
                let max = self.u32()?;
                Ok(Limits { min, max: Some(max) })
            }
            _ => self.fail("malformed limits flags"),
        }
    }

    fn table_type(&mut self) -> Result<TableType> {
        let elem = self.ref_type()?;
        Ok(TableType { elem, limits: self.limits()? })
    }

    fn global_type(&mut self) -> Result<GlobalType> {
        let ty = self.val_type()?;
        let mutable = match self.byte()? {
            0x00 => false,
            0x01 => true,
            _ => return self.fail("malformed mutability"),
        };
        Ok(GlobalType { ty, mutable })
    }

    fn const_expr(&mut self) -> Result<ConstOp> {
        let op = match self.byte()? {
            0x41 => ConstOp::I32(self.i32()?),
            0x42 => ConstOp::I64(self.i64()?),
            0x43 => ConstOp::F32(self.f32_bits()?),
            0x44 => ConstOp::F64(self.f64_bits()?),
            0x23 => ConstOp::GlobalGet(self.u32()?),
            0xd0 => ConstOp::RefNull(self.ref_type()?),
            0xd2 => ConstOp::RefFunc(self.u32()?),
            b => return self.fail(format!("unsupported constant expression opcode 0x{b:02x}")),
        };
        match self.byte()? {
            0x0b => Ok(op),
            _ => self.fail("constant expression must end with end"),
        }
    }

    fn vec<T>(&mut self, mut item: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        let n = self.u32()? as usize;
        // Each item takes at least one byte, which bounds a hostile count.
        if n > self.end - self.pos {
            return self.fail("vector length exceeds the section");
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(item(self)?);
        }
        Ok(out)
    }
}

/// Section ids in the order the binary format requires them (the custom
/// section, id 0, may appear anywhere).
const SECTION_ORDER: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 10, 11];

fn order_rank(id: u8) -> Option<usize> {
    SECTION_ORDER.iter().position(|&s| s == id)
}

/// Decodes a binary WebAssembly module.
pub fn decode(bytes: &[u8]) -> Result<Module> {
    let mut r = Reader::new(bytes);
    let magic = r.bytes_exact(4).map_err(|_| DecodeError { message: "magic header not detected".into(), offset: 0 })?;
    if magic != b"\0asm" {
        return Err(DecodeError { message: "magic header not detected".into(), offset: 0 });
    }
    let version = r.bytes_exact(4)?;
    if version != [1, 0, 0, 0] {
        return r.fail("unknown binary version");
    }

    let mut module = Module { bytes: bytes.to_vec(), ..Module::default() };
    let mut last_rank: Option<usize> = None;
    let mut func_count_declared: Option<usize> = None;
    let mut data_count_declared: Option<u32> = None;

    while !r.at_end() {
        let id = r.byte()?;
        let size = r.u32()? as usize;
        if size > r.end - r.pos {
            return r.fail("section size exceeds the module");
        }
        let start = r.pos;
        let end = start + size;
        let mut s = Reader::sub(bytes, start, end);

        if id == 0 {
            let name = s.name()?;
            let payload = bytes[s.pos..end].to_vec();
            module.custom.push((name, payload));
            r.pos = end;
            continue;
        }
        let rank = match order_rank(id) {
            Some(rank) => rank,
            None => return r.fail(format!("malformed section id {id}")),
        };
        if last_rank.is_some_and(|last| rank <= last) {
            return r.fail("unexpected section out of order");
        }
        last_rank = Some(rank);

        match id {
            1 => module.types = s.vec(|s| {
                if s.byte()? != 0x60 {
                    return s.fail("malformed function type");
                }
                let params = s.vec(|s| s.val_type())?;
                let results = s.vec(|s| s.val_type())?;
                Ok(FuncType { params, results })
            })?,
            2 => module.imports = s.vec(|s| {
                let module_name = s.name()?;
                let name = s.name()?;
                let desc = match s.byte()? {
                    0x00 => ImportDesc::Func(s.u32()?),
                    0x01 => ImportDesc::Table(s.table_type()?),
                    0x02 => ImportDesc::Memory(s.limits()?),
                    0x03 => ImportDesc::Global(s.global_type()?),
                    _ => return s.fail("malformed import kind"),
                };
                Ok(Import { module: module_name, name, desc })
            })?,
            3 => module.funcs = s.vec(|s| s.u32())?,
            4 => module.tables = s.vec(|s| s.table_type())?,
            5 => module.memories = s.vec(|s| s.limits())?,
            6 => module.globals = s.vec(|s| {
                let ty = s.global_type()?;
                let init = s.const_expr()?;
                Ok(Global { ty, init })
            })?,
            7 => module.exports = s.vec(|s| {
                let name = s.name()?;
                let kind = match s.byte()? {
                    0x00 => ExportKind::Func,
                    0x01 => ExportKind::Table,
                    0x02 => ExportKind::Memory,
                    0x03 => ExportKind::Global,
                    _ => return s.fail("malformed export kind"),
                };
                Ok(Export { name, kind, index: s.u32()? })
            })?,
            8 => module.start = Some(s.u32()?),
            9 => module.elems = s.vec(|s| decode_elem(s))?,
            12 => data_count_declared = Some(s.u32()?),
            10 => {
                let codes = s.vec(|s| {
                    let body_size = s.u32()? as usize;
                    if body_size > s.end - s.pos {
                        return s.fail("function body exceeds the section");
                    }
                    let body_start = s.pos;
                    let body_end = body_start + body_size;
                    let mut b = Reader::sub(s.bytes, body_start, body_end);
                    let mut locals = Vec::new();
                    let groups = b.vec(|b| {
                        let count = b.u32()?;
                        let ty = b.val_type()?;
                        Ok((count, ty))
                    })?;
                    let mut total: u64 = 0;
                    for (count, ty) in groups {
                        total += count as u64;
                        if total > 50_000 {
                            return b.fail("too many locals");
                        }
                        locals.extend(std::iter::repeat_n(ty, count as usize));
                    }
                    s.pos = body_end;
                    Ok(Code { locals, body: body_start..body_end })
                })?;
                func_count_declared = Some(codes.len());
                module.codes = codes;
            }
            11 => module.datas = s.vec(|s| {
                let mode = match s.u32()? {
                    0 => DataMode::Active { memory: 0, offset: s.const_expr()? },
                    1 => DataMode::Passive,
                    2 => {
                        let memory = s.u32()?;
                        DataMode::Active { memory, offset: s.const_expr()? }
                    }
                    _ => return s.fail("malformed data segment flags"),
                };
                let len = s.u32()? as usize;
                let bytes = s.bytes_exact(len)?.to_vec();
                Ok(Data { mode, bytes })
            })?,
            _ => unreachable!("section ids are checked above"),
        }
        if !s.at_end() {
            return s.fail("section size mismatch");
        }
        r.pos = end;
    }

    if let Some(count) = func_count_declared {
        if count != module.funcs.len() {
            return r.fail("function and code section have inconsistent lengths");
        }
    } else if !module.funcs.is_empty() {
        return r.fail("function and code section have inconsistent lengths");
    }
    if let Some(count) = data_count_declared {
        if count as usize != module.datas.len() {
            return r.fail("data count and data section have inconsistent lengths");
        }
    }
    Ok(module)
}

/// One element segment, in the binary's eight flag forms.
fn decode_elem(s: &mut Reader<'_>) -> Result<Elem> {
    let flags = s.u32()?;
    if flags > 7 {
        return s.fail("malformed element segment flags");
    }
    let passive_or_declarative = flags & 0b001 != 0;
    let explicit_table = flags & 0b010 != 0;
    let uses_exprs = flags & 0b100 != 0;
    let mode = if passive_or_declarative {
        if explicit_table { ElemMode::Declarative } else { ElemMode::Passive }
    } else {
        let table = if explicit_table { s.u32()? } else { 0 };
        ElemMode::Active { table, offset: s.const_expr()? }
    };
    // Forms with a declared element kind carry one; the others are funcref.
    let ty = if passive_or_declarative || explicit_table {
        if uses_exprs {
            s.ref_type()?
        } else {
            match s.byte()? {
                0x00 => ValType::FuncRef,
                _ => return s.fail("malformed element kind"),
            }
        }
    } else {
        ValType::FuncRef
    };
    let items = if uses_exprs {
        s.vec(|s| s.const_expr())?
    } else {
        s.vec(|s| Ok(ConstOp::RefFunc(s.u32()?)))?
    };
    Ok(Elem { ty, items, mode })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(module (func (export "add") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add))`
    fn add_module() -> Vec<u8> {
        let mut bytes = b"\0asm\x01\0\0\0".to_vec();
        bytes.extend([0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f]); // type
        bytes.extend([0x03, 0x02, 0x01, 0x00]); // function
        bytes.extend([0x07, 0x07, 0x01, 0x03, 0x61, 0x64, 0x64, 0x00, 0x00]); // export "add"
        bytes.extend([0x0a, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b]); // code
        bytes
    }

    #[test]
    fn decodes_types_functions_exports_and_code() {
        let module = decode(&add_module()).expect("decode");
        assert_eq!(module.types, vec![FuncType { params: vec![ValType::I32, ValType::I32], results: vec![ValType::I32] }]);
        assert_eq!(module.funcs, vec![0]);
        assert_eq!(module.exports, vec![Export { name: "add".into(), kind: ExportKind::Func, index: 0 }]);
        assert_eq!(module.codes.len(), 1);
        assert!(module.codes[0].locals.is_empty());
        assert_eq!(&module.bytes[module.codes[0].body.clone()], &[0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b]);
    }

    #[test]
    fn rejects_bad_magic_version_and_truncation() {
        assert!(decode(b"\0wasm\x01\0\0\0").is_err());
        assert!(decode(b"\0asm\x02\0\0\0").is_err());
        let mut truncated = add_module();
        truncated.truncate(truncated.len() - 3);
        assert!(decode(&truncated).is_err());
    }

    #[test]
    fn rejects_sections_out_of_order() {
        let mut bytes = b"\0asm\x01\0\0\0".to_vec();
        bytes.extend([0x03, 0x02, 0x01, 0x00]); // function before type
        bytes.extend([0x01, 0x01, 0x00]); // empty type section after it
        let error = decode(&bytes).unwrap_err();
        assert!(error.message.contains("out of order"), "{error}");
    }

    #[test]
    fn leb128_reads_signed_and_unsigned_forms() {
        let mut r = Reader::new(&[0xe5, 0x8e, 0x26]);
        assert_eq!(r.u32().unwrap(), 624485);
        let mut r = Reader::new(&[0x7f]);
        assert_eq!(r.i32().unwrap(), -1);
        let mut r = Reader::new(&[0xc0, 0xbb, 0x78]);
        assert_eq!(r.i32().unwrap(), -123456);
        let mut r = Reader::new(&[0x80, 0x80, 0x80, 0x80, 0x10]);
        assert!(r.u32().is_err(), "u32 must reject a value above 32 bits");
    }

    #[test]
    fn globals_memory_and_data_decode() {
        // memory 1 page min; global i32 mut = 7; data at offset 4 = "hi"
        let mut bytes = b"\0asm\x01\0\0\0".to_vec();
        bytes.extend([0x05, 0x03, 0x01, 0x00, 0x01]); // memory: min 1
        bytes.extend([0x06, 0x06, 0x01, 0x7f, 0x01, 0x41, 0x07, 0x0b]); // global mut i32 = 7
        bytes.extend([0x0b, 0x08, 0x01, 0x00, 0x41, 0x04, 0x0b, 0x02, 0x68, 0x69]); // data
        let module = decode(&bytes).expect("decode");
        assert_eq!(module.memories, vec![Limits { min: 1, max: None }]);
        assert_eq!(module.globals[0].init, ConstOp::I32(7));
        assert!(module.globals[0].ty.mutable);
        assert_eq!(module.datas[0].bytes, b"hi");
    }
}
