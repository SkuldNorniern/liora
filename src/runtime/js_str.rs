//! JavaScript string text.
//!
//! A [`JsStr`] is a shared, immutable piece of UTF-8 text that knows its UTF-16 length. Text and
//! reference count live in one allocation. The allocation may have spare room behind the text:
//! `s += x` writes into it when `s` is the newest text there, so building a string piece by piece
//! costs what is added, not what is already there. Older handles keep seeing their own length.
use std::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use std::cell::Cell;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::ptr::NonNull;

/// What precedes the text in its allocation.
struct Header {
    handles: Cell<u32>,
    /// Bytes written so far: the length of the newest text in the buffer.
    used: Cell<u32>,
    capacity: u32,
    /// The text came from an append, so another one is likely.
    appended: bool,
    /// Of a text that is not ASCII, once its UTF-16 units matter.
    marks: Cell<Option<Box<Marks>>>,
}

/// Where UTF-16 units are in a buffer. Every text in it is the start of the newest, so what is
/// found for one holds for all that are long enough.
struct Marks {
    /// A length in bytes and what it is in units.
    known: (u32, u32),
    /// The byte of the character holding unit `n * MARK_STEP`, times two, plus one when the unit
    /// is its second half.
    at: Vec<u32>,
}

const TEXT_AT: usize = std::mem::size_of::<Header>();

/// UTF-16 units between two marks of a text that is not ASCII.
const MARK_STEP: usize = 64;

/// Immutable, cheaply clonable JavaScript string text. Cloning bumps a count; the bytes are shared.
///
/// It is packed so that a `Value` has room for it beside its tag in 16 bytes.
#[repr(C, packed(4))]
pub struct JsStr {
    /// The length in bytes, and `ASCII`.
    size: u32,
    buffer: NonNull<Header>,
}

/// The longest text, in bytes. Longer ones are refused (see [`take_refusal`]).
pub const LONGEST: usize = (1 << 29) - 24;

/// How deep arrays and objects may nest where the runtime walks them by calling itself.
pub const DEEPEST: usize = 1_000;

const TOO_LONG: &str = "Invalid string length";

thread_local!(static REFUSED: Cell<Option<&'static str>> = const { Cell::new(None) });

/// The message of the RangeError the script is to get, when it asked since the last call for a
/// text over [`LONGEST`] (an empty one was made instead) or for a walk past [`DEEPEST`].
#[inline]
pub fn take_refusal() -> Option<&'static str> {
    REFUSED.get().inspect(|_| REFUSED.set(None))
}

/// Notes that a walk stopped because values nest too deeply.
#[cold]
pub fn refuse_depth() {
    REFUSED.set(Some("Maximum call stack size exceeded"));
}

/// A text put together piece by piece. Once it would pass [`LONGEST`] it is refused and holds
/// nothing, so pieces that repeat cannot use up the memory.
#[derive(Default)]
pub struct TextBuilder {
    text: String,
    full: bool,
}

impl TextBuilder {
    pub fn push(&mut self, piece: &str) {
        if self.full {
            return;
        }
        if self.text.len() + piece.len() > LONGEST {
            REFUSED.set(Some(TOO_LONG));
            *self = TextBuilder { text: String::new(), full: true };
            return;
        }
        self.text.push_str(piece);
    }

    /// Whether it was refused: nothing more needs to be added.
    pub fn is_full(&self) -> bool {
        self.full
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Takes back what was added after `len`.
    pub fn truncate(&mut self, len: usize) {
        self.text.truncate(len);
    }

    pub fn finish(self) -> String {
        self.text
    }
}

/// Set in `size` when the text is ASCII.
const ASCII: u32 = 1 << 31;

fn layout(capacity: usize) -> Layout {
    Layout::from_size_align(TEXT_AT + capacity, std::mem::align_of::<Header>()).expect("string size")
}

/// The UTF-16 length of `text`.
pub fn utf16_len(text: &str) -> usize {
    if text.is_ascii() { text.len() } else { text.chars().map(char::len_utf16).sum() }
}

impl JsStr {
    /// A buffer with room for `capacity` bytes, holding `parts` one after the other.
    fn build(parts: [&str; 2], ascii: bool, capacity: usize, appended: bool) -> JsStr {
        let len = parts[0].len() + parts[1].len();
        if len > LONGEST {
            REFUSED.set(Some(TOO_LONG));
            return JsStr::default();
        }
        let capacity = u32::try_from(capacity.max(len)).expect("string size");
        let layout = layout(capacity as usize);
        // SAFETY: the layout is never empty (it has the header), the header is written before
        // anything reads it, and both parts fit into `capacity` bytes behind it.
        unsafe {
            let Some(buffer) = NonNull::new(alloc(layout).cast::<Header>()) else { handle_alloc_error(layout) };
            buffer.write(Header { handles: Cell::new(1), used: Cell::new(len as u32), capacity, appended, marks: Cell::new(None) });
            let text = buffer.as_ptr().cast::<u8>().add(TEXT_AT);
            std::ptr::copy_nonoverlapping(parts[0].as_ptr(), text, parts[0].len());
            std::ptr::copy_nonoverlapping(parts[1].as_ptr(), text.add(parts[0].len()), parts[1].len());
            JsStr::with(buffer, len, ascii)
        }
    }

    fn with(buffer: NonNull<Header>, len: usize, ascii: bool) -> JsStr {
        JsStr { size: len as u32 | if ascii { ASCII } else { 0 }, buffer }
    }

    /// The length in bytes.
    #[inline(always)]
    fn bytes(&self) -> usize {
        (self.size & !ASCII) as usize
    }

    fn header(&self) -> &Header {
        // SAFETY: a handle keeps its buffer alive, and the header is only changed through cells.
        unsafe { &*self.buffer.as_ptr() }
    }

    fn text_start(&self) -> *mut u8 {
        // SAFETY: the text follows the header in the same allocation.
        unsafe { self.buffer.as_ptr().cast::<u8>().add(TEXT_AT) }
    }

    pub fn as_str(&self) -> &str {
        // SAFETY: the first `len` bytes were written as whole `str`s before this handle was made,
        // and are never written again: an append only writes behind `used`, which is not below it.
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(self.text_start(), self.bytes())) }
    }

    /// Whether two handles share the same text.
    pub fn ptr_eq(a: &JsStr, b: &JsStr) -> bool {
        a.address() == b.address() && a.bytes() == b.bytes()
    }

    /// Where the text is, the same for all handles of it.
    #[inline(always)]
    pub(crate) fn address(&self) -> usize {
        self.buffer.as_ptr() as usize
    }

    /// How many handles share this one's buffer.
    pub(crate) fn handles(&self) -> u32 {
        self.header().handles.get()
    }

    /// The UTF-16 length: what `length` is in JavaScript.
    pub fn units(&self) -> usize {
        if self.is_ascii() { self.bytes() } else { self.marked(|marks| marks.known.1 as usize) }
    }

    #[inline(always)]
    pub fn is_ascii(&self) -> bool {
        self.size & ASCII != 0
    }

    /// Reads the marks, which cover this whole text and say how many units it has.
    fn marked<T>(&self, read: impl FnOnce(&Marks) -> T) -> T {
        let header = self.header();
        let mut marks = header.marks.take().unwrap_or_else(|| Box::new(Marks { known: (0, 0), at: vec![0] }));
        let len = self.bytes();
        if marks.known.0 as usize != len {
            // On from the last mark within this text.
            let mut mark = marks.at.partition_point(|at| (at / 2) as usize <= len) - 1;
            let mut byte = (marks.at[mark] / 2) as usize;
            let mut unit = mark * MARK_STEP - (marks.at[mark] % 2) as usize;
            for character in self.as_str()[byte..].chars() {
                let next = (mark + 1) * MARK_STEP;
                if unit + character.len_utf16() > next {
                    mark += 1;
                    if mark == marks.at.len() {
                        marks.at.push(byte as u32 * 2 + (next - unit) as u32);
                    }
                }
                unit += character.len_utf16();
                byte += character.len_utf8();
            }
            marks.known = (len as u32, unit as u32);
        }
        let result = read(&marks);
        header.marks.set(Some(marks));
        result
    }

    /// The text of one ASCII character, shared between all its uses.
    pub fn of_ascii(byte: u8) -> JsStr {
        thread_local! {
            static SINGLE: [JsStr; 128] = std::array::from_fn(|byte| JsStr::from((byte as u8 as char).encode_utf8(&mut [0; 4]) as &str));
        }
        debug_assert!(byte < 128);
        SINGLE.with(|single| single[usize::from(byte & 127)].clone())
    }

    /// This text `count` times.
    pub fn repeat(&self, count: usize) -> JsStr {
        if self.bytes().checked_mul(count).is_none_or(|len| len > LONGEST) {
            REFUSED.set(Some(TOO_LONG));
            return JsStr::default();
        }
        JsStr::from(self.as_str().repeat(count))
    }

    /// This text followed by `tail`.
    pub fn append(&self, tail: &str) -> JsStr {
        if tail.is_empty() {
            return self.clone();
        }
        let header = self.header();
        let (len, ascii) = (self.bytes(), self.is_ascii() && tail.is_ascii());
        if header.used.get() as usize == len && len + tail.len() <= header.capacity as usize {
            // SAFETY: the bytes from `used` to `capacity` belong to no text yet, so nothing refers
            // to them, and `tail` fits. `tail` may lie in this buffer, but only below `used`.
            unsafe { std::ptr::copy_nonoverlapping(tail.as_ptr(), self.text_start().add(len), tail.len()) };
            header.used.set((len + tail.len()) as u32);
            header.handles.set(header.handles.get().checked_add(1).expect("string handles"));
            return JsStr::with(self.buffer, len + tail.len(), ascii);
        }
        let total = len + tail.len();
        let capacity = if header.appended { (total + total / 2).clamp(64, LONGEST.max(total)) } else { total };
        JsStr::build([self, tail], ascii, capacity, true)
    }

    /// Where UTF-16 unit `unit` is: the byte its character starts at, and whether the unit is the
    /// second half of that character. `unit` may be the length.
    fn locate(&self, unit: usize) -> (usize, bool) {
        if self.is_ascii() {
            return (unit, false);
        }
        if unit >= self.units() {
            return (self.bytes(), false);
        }
        let text = self.as_str();
        let mark = self.marked(|marks| marks.at[unit / MARK_STEP]);
        walk(text, (mark / 2) as usize, mark % 2 == 1, unit % MARK_STEP)
    }

    /// The UTF-16 unit at `index`.
    pub fn unit_at(&self, index: usize) -> Option<u16> {
        if index >= self.units() {
            return None;
        }
        if self.is_ascii() {
            return Some(u16::from(self.as_bytes()[index]));
        }
        let (byte, half) = self.locate(index);
        let mut pair = [0; 2];
        self.as_str()[byte..].chars().next()?.encode_utf16(&mut pair);
        Some(pair[usize::from(half)])
    }

    /// The character at UTF-16 `index` as a text: half of a surrogate pair is U+FFFD.
    pub fn char_at(&self, index: usize) -> Option<JsStr> {
        let unit = self.unit_at(index)?;
        Some(match u8::try_from(unit) {
            Ok(byte) if byte < 128 => JsStr::of_ascii(byte),
            _ => JsStr::from(char::from_u32(u32::from(unit)).unwrap_or('\u{FFFD}').encode_utf8(&mut [0; 4]) as &str),
        })
    }

    /// The text from UTF-16 unit `from` up to `to`. A pair cut in half leaves U+FFFD.
    pub fn slice_units(&self, from: usize, to: usize) -> JsStr {
        let to = to.min(self.units());
        if from >= to {
            return JsStr::default();
        }
        if from == 0 && to == self.units() {
            return self.clone();
        }
        if self.is_ascii() {
            if to - from == 1 {
                return JsStr::of_ascii(self.as_bytes()[from]);
            }
            return JsStr::build([&self.as_str()[from..to], ""], true, 0, false);
        }
        let ((mut start, cut_start), (end, cut_end)) = (self.locate(from), self.locate(to));
        if cut_start {
            start += self.as_str()[start..].chars().next().map_or(0, char::len_utf8);
        }
        let middle = &self.as_str()[start..end];
        if !cut_start && !cut_end {
            return JsStr::build([middle, ""], middle.is_ascii(), 0, false);
        }
        let half = |cut: bool| if cut { "\u{FFFD}" } else { "" };
        JsStr::from(format!("{}{middle}{}", half(cut_start), half(cut_end)))
    }

    /// The UTF-16 index of the first `needle` at or after `from`.
    pub fn find_units(&self, needle: &str, from: usize) -> Option<usize> {
        let (mut start, cut) = self.locate(from.min(self.units()));
        let mut unit = from.min(self.units());
        if cut {
            start += self.as_str()[start..].chars().next().map_or(0, char::len_utf8);
            unit += 1;
        }
        let rest = &self.as_str()[start..];
        let found = rest.find(needle)?;
        Some(unit + if self.is_ascii() { found } else { utf16_len(&rest[..found]) })
    }

    /// The UTF-16 index of the last `needle` that starts at or before `from`.
    pub fn rfind_units(&self, needle: &str, from: usize) -> Option<usize> {
        let (start, _) = self.locate(from.min(self.units()));
        let mut end = (start + needle.len()).min(self.bytes());
        while !self.as_str().is_char_boundary(end) {
            end -= 1;
        }
        let found = self.as_str()[..end].rfind(needle)?;
        Some(if self.is_ascii() { found } else { utf16_len(&self.as_str()[..found]) })
    }
}

/// Goes `units` UTF-16 units on from the character at `byte` (from its second half when `half`).
fn walk(text: &str, byte: usize, half: bool, units: usize) -> (usize, bool) {
    let mut left = units + usize::from(half);
    let mut at = byte;
    for character in text[byte..].chars() {
        if left < character.len_utf16() {
            return (at, left == 1);
        }
        left -= character.len_utf16();
        at += character.len_utf8();
    }
    (at, false)
}

impl Clone for JsStr {
    fn clone(&self) -> JsStr {
        let handles = &self.header().handles;
        handles.set(handles.get().checked_add(1).expect("string handles"));
        JsStr { size: self.size, buffer: self.buffer }
    }
}

impl Drop for JsStr {
    fn drop(&mut self) {
        let header = self.header();
        let left = header.handles.get() - 1;
        header.handles.set(left);
        if left == 0 {
            header.marks.take();
            let layout = layout(header.capacity as usize);
            // SAFETY: this was the last handle, and the buffer was allocated with this layout.
            unsafe { dealloc(self.buffer.as_ptr().cast(), layout) };
        }
    }
}

impl Default for JsStr {
    fn default() -> JsStr {
        thread_local!(static EMPTY: JsStr = JsStr::build(["", ""], true, 0, false));
        EMPTY.with(Clone::clone)
    }
}

impl From<&str> for JsStr {
    fn from(text: &str) -> JsStr {
        if text.is_empty() { JsStr::default() } else { JsStr::build([text, ""], text.is_ascii(), 0, false) }
    }
}

impl From<String> for JsStr {
    fn from(text: String) -> JsStr {
        JsStr::from(text.as_str())
    }
}

impl From<&String> for JsStr {
    fn from(text: &String) -> JsStr {
        JsStr::from(text.as_str())
    }
}

impl From<JsStr> for String {
    fn from(text: JsStr) -> String {
        text.as_str().to_string()
    }
}

impl Deref for JsStr {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for JsStr {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl std::borrow::Borrow<str> for JsStr {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for JsStr {
    fn eq(&self, other: &JsStr) -> bool {
        self.bytes() == other.bytes() && (self.address() == other.address() || self.as_str() == other.as_str())
    }
}

impl Eq for JsStr {}

impl PartialOrd for JsStr {
    fn partial_cmp(&self, other: &JsStr) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for JsStr {
    fn cmp(&self, other: &JsStr) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl Hash for JsStr {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl PartialEq<str> for JsStr {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for JsStr {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl fmt::Display for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

#[cfg(test)]
mod tests {
    use super::JsStr;

    #[test]
    fn appended_texts_share_a_buffer_and_keep_their_own_length() {
        let mut text = JsStr::from("a");
        let mut kept = Vec::new();
        for _ in 0..500 {
            text = text.append("한b");
            kept.push(text.clone());
        }
        assert_eq!(text.units(), 1001);
        assert_eq!(kept[1].as_str(), "a한b한b");
        // Two continuations of one text: the second must not overwrite the first.
        let (left, right) = (kept[10].append("left"), kept[10].append("right"));
        assert!(left.ends_with("bleft") && right.ends_with("bright"));
        let base = text.append("!");
        let (first, second) = (base.append("1"), base.append("2"));
        assert!(first.ends_with("!1") && second.ends_with("!2") && base.ends_with('!'));
        let doubled = base.append(&base);
        assert_eq!(doubled.len(), base.len() * 2);
    }

    #[test]
    fn older_texts_of_a_buffer_have_their_own_units() {
        let mut text = JsStr::from("x");
        let mut kept = Vec::new();
        for round in 0..300 {
            text = text.append(["a", "한", "😀", "é😀"][round % 4]);
            kept.push((text.clone(), text.encode_utf16().count()));
        }
        // Longest first, so that marks exist past the shorter ones; then again the other way.
        for (text, units) in kept.iter().rev().chain(&kept) {
            assert_eq!(text.units(), *units);
            let last = text.encode_utf16().last();
            assert_eq!(text.unit_at(units - 1), last);
            assert_eq!(text.unit_at(*units), None);
        }
    }

    #[test]
    fn units_match_utf16_for_every_index() {
        let source = "ab한글😀c".repeat(60);
        let text = JsStr::from(source.as_str());
        let units: Vec<u16> = source.encode_utf16().collect();
        assert_eq!(text.units(), units.len());
        for index in (0..units.len()).rev().chain(0..units.len() + 2) {
            assert_eq!(text.unit_at(index), units.get(index).copied(), "unit {index}");
            for size in [0, 1, 2, 7, 90] {
                let end = (index + size).min(units.len());
                let expected = if index < end { String::from_utf16_lossy(&units[index..end]) } else { String::new() };
                assert_eq!(text.slice_units(index, end), expected.as_str(), "slice {index}..{end}");
            }
        }
        assert_eq!(text.find_units("글", 4), Some(10));
        assert_eq!(text.find_units("c", 5), Some(6));
        assert_eq!(text.rfind_units("한", 8), Some(2));
        assert_eq!(text.rfind_units("한", 9), Some(9));
        assert_eq!(text.find_units("", 3), Some(3));
    }
}
