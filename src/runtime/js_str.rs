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

mod builder;
pub mod lone;

pub use builder::TextBuilder;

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
    /// Where lone surrogates are: the byte of the U+FFFD standing in for one, and the unit. Only
    /// entries below the length of a text count for it.
    lone: Vec<(u32, u16)>,
}

/// Where the text is from a buffer's address on, and the count of its handles.
pub(crate) const TEXT_AT: usize = std::mem::size_of::<Header>();
pub(crate) const HANDLES_AT: usize = std::mem::offset_of!(Header, handles);
pub(crate) const BUFFER_AT: usize = std::mem::offset_of!(JsStr, buffer);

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

/// Set in `size` when the text is ASCII.
pub(crate) const ASCII: u32 = 1 << 31;

/// Set in `size` when the text has lone surrogates: U+FFFD in the text, the real unit in `Marks`.
const LONE: u32 = 1 << 30;

fn layout(capacity: usize) -> Layout {
    Layout::from_size_align(TEXT_AT + capacity, std::mem::align_of::<Header>()).expect("string size")
}

/// The UTF-16 length of `text`.
pub fn utf16_len(text: &str) -> usize {
    if text.is_ascii() { text.len() } else { text.chars().map(char::len_utf16).sum() }
}

thread_local! {
    static SINGLE: [JsStr; 128] = std::array::from_fn(|byte| JsStr::from((byte as u8 as char).encode_utf8(&mut [0; 4]) as &str));
}

/// Where this thread keeps the texts of one ASCII character.
pub(crate) fn singles() -> *const JsStr {
    SINGLE.with(|single| single.as_ptr())
}

impl JsStr {
    /// A buffer with room for `capacity` bytes, holding `parts` one after the other, without lone
    /// surrogates.
    #[inline]
    fn build_plain(parts: [&str; 2], ascii: bool, capacity: usize, appended: bool) -> JsStr {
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
            JsStr::with(buffer, len, if ascii { ASCII } else { 0 })
        }
    }

    /// Like `build_plain`; `lone` lists the lone surrogates in `parts`, by byte.
    fn build(parts: [&str; 2], ascii: bool, lone: Vec<(u32, u16)>, capacity: usize, appended: bool) -> JsStr {
        if lone.is_empty() {
            return JsStr::build_plain(parts, ascii, capacity, appended);
        }
        let len = parts[0].len() + parts[1].len();
        if len > LONGEST {
            REFUSED.set(Some(TOO_LONG));
            return JsStr::default();
        }
        let capacity = u32::try_from(capacity.max(len)).expect("string size");
        let layout = layout(capacity as usize);
        let marks = Box::new(Marks { known: (0, 0), at: vec![0], lone });
        // SAFETY: the layout is never empty (it has the header), the header is written before
        // anything reads it, and both parts fit into `capacity` bytes behind it.
        unsafe {
            let Some(buffer) = NonNull::new(alloc(layout).cast::<Header>()) else { handle_alloc_error(layout) };
            buffer.write(Header { handles: Cell::new(1), used: Cell::new(len as u32), capacity, appended, marks: Cell::new(Some(marks)) });
            let text = buffer.as_ptr().cast::<u8>().add(TEXT_AT);
            std::ptr::copy_nonoverlapping(parts[0].as_ptr(), text, parts[0].len());
            std::ptr::copy_nonoverlapping(parts[1].as_ptr(), text.add(parts[0].len()), parts[1].len());
            JsStr::with(buffer, len, LONE)
        }
    }

    fn with(buffer: NonNull<Header>, len: usize, flags: u32) -> JsStr {
        JsStr { size: len as u32 | flags, buffer }
    }

    /// The length in bytes.
    #[inline(always)]
    fn bytes(&self) -> usize {
        (self.size & !(ASCII | LONE)) as usize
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

    /// Whether the text has a lone surrogate, which its `str` shows as U+FFFD.
    #[inline(always)]
    pub fn has_lone(&self) -> bool {
        self.size & LONE != 0
    }

    /// Reads the marks, which cover this whole text and say how many units it has.
    fn marked<T>(&self, read: impl FnOnce(&Marks) -> T) -> T {
        let header = self.header();
        let mut marks = header.marks.take().unwrap_or_else(|| Box::new(Marks { known: (0, 0), at: vec![0], lone: Vec::new() }));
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

    /// Reads the lone surrogates of this text. `read` must not use another text of this buffer.
    fn with_lone<T>(&self, read: impl FnOnce(&[(u32, u16)]) -> T) -> T {
        let header = self.header();
        let marks = header.marks.take();
        let below = self.bytes() as u32;
        let result = match &marks {
            Some(marks) => read(&marks.lone[..marks.lone.partition_point(|(at, _)| *at < below)]),
            None => read(&[]),
        };
        header.marks.set(marks);
        result
    }

    /// The lone surrogates of this text: the byte and the unit.
    pub(crate) fn lone_list(&self) -> Vec<(u32, u16)> {
        if self.has_lone() { self.with_lone(<[_]>::to_vec) } else { Vec::new() }
    }

    /// The unit of the lone surrogate whose U+FFFD is at `byte`.
    fn lone_unit(&self, byte: usize) -> Option<u16> {
        if !self.has_lone() {
            return None;
        }
        self.with_lone(|lone| lone.binary_search_by_key(&(byte as u32), |entry| entry.0).ok().map(|at| lone[at].1))
    }

    /// The text of one ASCII character, shared between all its uses.
    pub fn of_ascii(byte: u8) -> JsStr {
        debug_assert!(byte < 128);
        SINGLE.with(|single| single[usize::from(byte & 127)].clone())
    }

    /// This text `count` times.
    pub fn repeat(&self, count: usize) -> JsStr {
        if self.bytes().checked_mul(count).is_none_or(|len| len > LONGEST) {
            REFUSED.set(Some(TOO_LONG));
            return JsStr::default();
        }
        if self.has_lone() {
            let mut text = TextBuilder::default();
            for _ in 0..count {
                text.push_js(self);
            }
            return text.finish_js();
        }
        JsStr::from(self.as_str().repeat(count))
    }

    /// This text followed by `tail`, which has no lone surrogate.
    pub fn append_str(&self, tail: &str) -> JsStr {
        self.grow(tail, &[], false)
    }

    /// This text followed by `tail`.
    pub fn append(&self, tail: &JsStr) -> JsStr {
        if !tail.has_lone() && !self.has_lone() {
            return self.grow(tail.as_str(), &[], false);
        }
        if tail.is_empty() {
            return self.clone();
        }
        let lone = tail.lone_list();
        let joins = self.ends_with_high() && lone.first().is_some_and(|&(at, unit)| at == 0 && (0xDC00..0xE000).contains(&unit));
        if joins {
            let mut text = TextBuilder::default();
            text.push_js(self);
            text.push_js(tail);
            return text.finish_js();
        }
        self.grow(tail.as_str(), &lone, true)
    }

    /// Whether the text ends in a lone high surrogate.
    fn ends_with_high(&self) -> bool {
        self.has_lone() && self.with_lone(|lone| lone.last().is_some_and(|&(at, unit)| at as usize + 3 == self.bytes() && unit < 0xDC00))
    }

    fn grow(&self, tail: &str, lone: &[(u32, u16)], tail_lone: bool) -> JsStr {
        if tail.is_empty() {
            return self.clone();
        }
        let header = self.header();
        let (len, ascii) = (self.bytes(), self.is_ascii() && tail.is_ascii());
        let flags = if self.has_lone() || tail_lone { LONE } else if ascii { ASCII } else { 0 };
        if header.used.get() as usize == len && len + tail.len() <= header.capacity as usize {
            // SAFETY: the bytes from `used` to `capacity` belong to no text yet, so nothing refers
            // to them, and `tail` fits. `tail` may lie in this buffer, but only below `used`.
            unsafe { std::ptr::copy_nonoverlapping(tail.as_ptr(), self.text_start().add(len), tail.len()) };
            header.used.set((len + tail.len()) as u32);
            header.handles.set(header.handles.get().checked_add(1).expect("string handles"));
            if tail_lone {
                let mut marks = header.marks.take().unwrap_or_else(|| Box::new(Marks { known: (0, 0), at: vec![0], lone: Vec::new() }));
                marks.lone.truncate(marks.lone.partition_point(|(at, _)| (*at as usize) < len));
                marks.lone.extend(lone.iter().map(|&(at, unit)| (at + len as u32, unit)));
                header.marks.set(Some(marks));
            }
            return JsStr::with(self.buffer, len + tail.len(), flags);
        }
        let total = len + tail.len();
        let capacity = if header.appended { (total + total / 2).clamp(64, LONGEST.max(total)) } else { total };
        if !self.has_lone() && !tail_lone {
            return JsStr::build_plain([self.as_str(), tail], ascii, capacity, true);
        }
        let mut all = self.lone_list();
        all.extend(lone.iter().map(|&(at, unit)| (at + len as u32, unit)));
        JsStr::build([self.as_str(), tail], ascii, all, capacity, true)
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
        let character = self.as_str()[byte..].chars().next()?;
        if character == '\u{FFFD}' && let Some(unit) = self.lone_unit(byte) {
            return Some(unit);
        }
        let mut pair = [0; 2];
        character.encode_utf16(&mut pair);
        Some(pair[usize::from(half)])
    }

    /// The code point at UTF-16 `index` and how many units it takes: a lone surrogate is itself.
    pub fn code_point_at(&self, index: usize) -> Option<(u32, usize)> {
        if index >= self.units() {
            return None;
        }
        if self.is_ascii() {
            return Some((u32::from(self.as_bytes()[index]), 1));
        }
        let (byte, half) = self.locate(index);
        let character = self.as_str()[byte..].chars().next()?;
        if half {
            let mut pair = [0; 2];
            character.encode_utf16(&mut pair);
            return Some((u32::from(pair[1]), 1));
        }
        if character == '\u{FFFD}' && let Some(unit) = self.lone_unit(byte) {
            return Some((u32::from(unit), 1));
        }
        Some((character as u32, character.len_utf16()))
    }

    /// The character at UTF-16 `index` as a text: half of a surrogate pair is that lone half.
    pub fn char_at(&self, index: usize) -> Option<JsStr> {
        let unit = self.unit_at(index)?;
        Some(match u8::try_from(unit) {
            Ok(byte) if byte < 128 => JsStr::of_ascii(byte),
            _ => JsStr::from_unit(unit),
        })
    }

    /// The code point at `byte`, which is on a character boundary, as a text, and the byte after it.
    pub fn code_point_text_at_byte(&self, byte: usize) -> Option<(JsStr, usize)> {
        let character = self.as_str().get(byte..)?.chars().next()?;
        let text = if let Some(unit) = self.lone_unit(byte).filter(|_| character == '\u{FFFD}') {
            JsStr::from_unit(unit)
        } else if character.is_ascii() {
            JsStr::of_ascii(character as u8)
        } else {
            JsStr::from(character.encode_utf8(&mut [0; 4]) as &str)
        };
        Some((text, byte + character.len_utf8()))
    }

    /// The code points of the text, each as a text.
    pub fn code_point_texts(&self) -> impl Iterator<Item = JsStr> + '_ {
        let mut byte = 0;
        std::iter::from_fn(move || {
            let (text, after) = self.code_point_text_at_byte(byte)?;
            byte = after;
            Some(text)
        })
    }

    /// The text of one UTF-16 unit.
    pub fn from_unit(unit: u16) -> JsStr {
        match char::from_u32(u32::from(unit)) {
            Some(character) => JsStr::from(character.encode_utf8(&mut [0; 4]) as &str),
            None => JsStr::build(["\u{FFFD}", ""], false, vec![(0, unit)], 0, false),
        }
    }

    /// The text of these UTF-16 units: a high and a low surrogate next to each other make one
    /// character.
    pub fn from_units(units: &[u16]) -> JsStr {
        let mut text = TextBuilder::default();
        for &unit in units {
            text.push_unit(unit);
        }
        text.finish_js()
    }

    /// The UTF-16 units of the text.
    pub fn to_units(&self) -> Vec<u16> {
        if self.is_ascii() {
            return self.as_bytes().iter().map(|&byte| u16::from(byte)).collect();
        }
        let mut units = Vec::with_capacity(self.units());
        let lone = self.lone_list();
        let mut next = 0;
        for (at, character) in self.as_str().char_indices() {
            if character == '\u{FFFD}' && lone.get(next).is_some_and(|entry| entry.0 as usize == at) {
                units.push(lone[next].1);
                next += 1;
            } else {
                let mut pair = [0; 2];
                units.extend_from_slice(character.encode_utf16(&mut pair));
            }
        }
        units
    }

    /// The code points of the text, a lone surrogate being its own unit.
    pub fn to_code_points(&self) -> Vec<u32> {
        if self.is_ascii() {
            return self.as_bytes().iter().map(|&byte| u32::from(byte)).collect();
        }
        let mut points = Vec::with_capacity(self.bytes());
        let lone = self.lone_list();
        let mut next = 0;
        for (at, character) in self.as_str().char_indices() {
            if character == '\u{FFFD}' && lone.get(next).is_some_and(|entry| entry.0 as usize == at) {
                points.push(u32::from(lone[next].1));
                next += 1;
            } else {
                points.push(character as u32);
            }
        }
        points
    }

    /// The text from UTF-16 unit `from` up to `to`. A pair cut in half leaves the lone half.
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
            return JsStr::build_plain([&self.as_str()[from..to], ""], true, 0, false);
        }
        let ((mut start, cut_start), (end, cut_end)) = (self.locate(from), self.locate(to));
        let text = self.as_str();
        let first = text[start..].chars().next();
        if cut_start {
            start += first.map_or(0, char::len_utf8);
        }
        if !cut_start && !cut_end && !self.has_lone() {
            let middle = &text[start..end];
            return JsStr::build_plain([middle, ""], middle.is_ascii(), 0, false);
        }
        let mut result = TextBuilder::default();
        if cut_start && let Some(character) = first {
            result.push_unit(character.encode_utf16(&mut [0; 2])[1]);
        }
        result.push_range(self, start, end);
        if cut_end && let Some(character) = text[end..].chars().next() {
            result.push_unit(character.encode_utf16(&mut [0; 2])[0]);
        }
        result.finish_js()
    }

    /// The UTF-16 index of the first `needle` at or after `from`.
    pub fn find_units(&self, needle: &JsStr, from: usize) -> Option<usize> {
        if self.has_lone() || needle.has_lone() {
            return self.find_units_lone(needle, from);
        }
        let needle = needle.as_str();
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

    #[cold]
    #[inline(never)]
    fn find_units_lone(&self, needle: &JsStr, from: usize) -> Option<usize> {
        let (haystack, needle) = (self.to_units(), needle.to_units());
        let from = from.min(haystack.len());
        (from..=haystack.len().checked_sub(needle.len())?).find(|&at| haystack[at..at + needle.len()] == needle[..])
    }

    #[cold]
    #[inline(never)]
    fn rfind_units_lone(&self, needle: &JsStr, from: usize) -> Option<usize> {
        let (haystack, needle) = (self.to_units(), needle.to_units());
        let last = haystack.len().checked_sub(needle.len())?;
        (0..=from.min(last)).rev().find(|&at| haystack[at..at + needle.len()] == needle[..])
    }

    /// The UTF-16 index of the last `needle` that starts at or before `from`.
    pub fn rfind_units(&self, needle: &JsStr, from: usize) -> Option<usize> {
        if self.has_lone() || needle.has_lone() {
            return self.rfind_units_lone(needle, from);
        }
        let needle = needle.as_str();
        let (start, _) = self.locate(from.min(self.units()));
        let mut end = (start + needle.len()).min(self.bytes());
        while !self.as_str().is_char_boundary(end) {
            end -= 1;
        }
        let found = self.as_str()[..end].rfind(needle)?;
        Some(if self.is_ascii() { found } else { utf16_len(&self.as_str()[..found]) })
    }

    /// Whether `other` is the text at UTF-16 index `at`.
    pub fn matches_at(&self, other: &JsStr, at: usize) -> bool {
        if !self.has_lone() && !other.has_lone() && at == 0 {
            return self.as_str().starts_with(other.as_str());
        }
        let end = at + other.units();
        end <= self.units() && self.slice_units(at, end) == *other
    }

    /// The same text with `change` applied to each stretch between lone surrogates, which stay.
    pub fn map_text(&self, mut change: impl FnMut(&str) -> String) -> JsStr {
        if !self.has_lone() {
            return JsStr::from(change(self.as_str()));
        }
        let mut result = TextBuilder::default();
        let mut start = 0;
        for (at, unit) in self.lone_list() {
            result.push(&change(&self.as_str()[start..at as usize]));
            result.push_unit(unit);
            start = at as usize + 3;
        }
        result.push(&change(&self.as_str()[start..]));
        result.finish_js()
    }

    /// The text without the characters at its start (`start`) and end (`end`) that `strip` takes.
    pub fn trim_by(&self, start: bool, end: bool, strip: impl Fn(char) -> bool) -> JsStr {
        let text = self.as_str();
        let mut from = 0;
        let mut to = text.len();
        if start {
            from = text.len() - text.trim_start_matches(&strip).len();
        }
        if end {
            to = from + text[from..].trim_end_matches(&strip).len();
        }
        if from == 0 && to == text.len() {
            return self.clone();
        }
        if !self.has_lone() {
            return JsStr::from(&text[from..to]);
        }
        let mut result = TextBuilder::default();
        result.push_range(self, from, to);
        result.finish_js()
    }

    /// The parts between the places `separator` is found.
    pub fn split_units(&self, separator: &JsStr) -> Vec<JsStr> {
        let (mut parts, mut from) = (Vec::new(), 0);
        while let Some(at) = self.find_units(separator, from) {
            parts.push(self.slice_units(from, at));
            from = at + separator.units();
        }
        parts.push(self.slice_units(from, self.units()));
        parts
    }

    /// The text with each lone surrogate replaced by U+FFFD.
    pub fn to_well_formed(&self) -> JsStr {
        if !self.has_lone() { self.clone() } else { JsStr::from(self.as_str()) }
    }

    /// The text of `carrier`, in which a lone surrogate is written as [`lone::MARK`] and a
    /// private use character, and [`lone::MARK`] itself twice.
    pub fn from_carrier(carrier: &str) -> JsStr {
        lone::decode(carrier)
    }

    /// The text as a `str` that keeps lone surrogates apart, for names that are stored as `str`.
    pub fn carrier(&self) -> std::borrow::Cow<'_, str> {
        lone::encode(self)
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
        thread_local!(static EMPTY: JsStr = JsStr::build_plain(["", ""], true, 0, false));
        EMPTY.with(Clone::clone)
    }
}

impl From<&str> for JsStr {
    fn from(text: &str) -> JsStr {
        if text.is_empty() { JsStr::default() } else { JsStr::build_plain([text, ""], text.is_ascii(), 0, false) }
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
        if self.bytes() != other.bytes() {
            return false;
        }
        if self.address() == other.address() {
            return true;
        }
        self.as_str() == other.as_str() && (!(self.has_lone() || other.has_lone()) || self.same_lone(other))
    }
}

impl JsStr {
    #[cold]
    fn same_lone(&self, other: &JsStr) -> bool {
        self.has_lone() && other.has_lone() && self.with_lone(|mine| other.with_lone(|theirs| mine == theirs))
    }
}

impl Eq for JsStr {}

impl PartialOrd for JsStr {
    fn partial_cmp(&self, other: &JsStr) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for JsStr {
    /// By UTF-16 units, as JavaScript compares.
    fn cmp(&self, other: &JsStr) -> std::cmp::Ordering {
        if self.has_lone() || other.has_lone() {
            return self.to_units().cmp(&other.to_units());
        }
        let (a, b) = (self.as_bytes(), other.as_bytes());
        if self.is_ascii() && other.is_ascii() {
            return a.cmp(b);
        }
        let Some(at) = a.iter().zip(b).position(|(x, y)| x != y) else { return a.len().cmp(&b.len()) };
        let mut start = at;
        while start > 0 && a[start] & 0xC0 == 0x80 {
            start -= 1;
        }
        let first = self.as_str()[start..].chars().next().map(|c| c.encode_utf16(&mut [0; 2]).to_vec());
        let second = other.as_str()[start..].chars().next().map(|c| c.encode_utf16(&mut [0; 2]).to_vec());
        first.cmp(&second)
    }
}

impl Hash for JsStr {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl PartialEq<str> for JsStr {
    fn eq(&self, other: &str) -> bool {
        !self.has_lone() && self.as_str() == other
    }
}

impl PartialEq<&str> for JsStr {
    fn eq(&self, other: &&str) -> bool {
        !self.has_lone() && self.as_str() == *other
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
            text = text.append_str("한b");
            kept.push(text.clone());
        }
        assert_eq!(text.units(), 1001);
        assert_eq!(kept[1].as_str(), "a한b한b");
        // Two continuations of one text: the second must not overwrite the first.
        let (left, right) = (kept[10].append_str("left"), kept[10].append_str("right"));
        assert!(left.ends_with("bleft") && right.ends_with("bright"));
        let base = text.append_str("!");
        let (first, second) = (base.append_str("1"), base.append_str("2"));
        assert!(first.ends_with("!1") && second.ends_with("!2") && base.ends_with('!'));
        let doubled = base.append_str(&base);
        assert_eq!(doubled.len(), base.len() * 2);
    }

    #[test]
    fn older_texts_of_a_buffer_have_their_own_units() {
        let mut text = JsStr::from("x");
        let mut kept = Vec::new();
        for round in 0..300 {
            text = text.append_str(["a", "한", "😀", "é😀"][round % 4]);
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
                let slice = text.slice_units(index, end);
                let found: Vec<u16> = (0..slice.units()).filter_map(|at| slice.unit_at(at)).collect();
                assert_eq!(found, units[index.min(end)..end], "slice {index}..{end}");
            }
        }
        assert_eq!(text.find_units(&JsStr::from("글"), 4), Some(10));
        assert_eq!(text.find_units(&JsStr::from("c"), 5), Some(6));
        assert_eq!(text.rfind_units(&JsStr::from("한"), 8), Some(2));
        assert_eq!(text.rfind_units(&JsStr::from("한"), 9), Some(9));
        assert_eq!(text.find_units(&JsStr::from(""), 3), Some(3));
    }

    #[test]
    fn lone_surrogates_compare_hash_and_order_by_units() {
        use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
        let hash = |text: &JsStr| BuildHasherDefault::<DefaultHasher>::default().hash_one(text);
        let (high, low) = (JsStr::from_units(&[0xD83D]), JsStr::from_units(&[0xDE00]));
        assert!(high.has_lone() && low.has_lone());
        assert_ne!(high, low);
        assert_ne!(high, JsStr::from("\u{FFFD}"));
        assert_eq!(high, JsStr::from_units(&[0xD83D]));
        assert_eq!(hash(&high), hash(&JsStr::from_units(&[0xD83D])));
        assert!(high < low);
        assert!(JsStr::from_units(&[0xD83D, 0x61]) < JsStr::from("\u{1F600}"));
        assert!(JsStr::from("\u{E000}") > JsStr::from("\u{1F600}"));
    }

    #[test]
    fn lone_halves_join_into_a_pair_when_appended() {
        let joined = JsStr::from_units(&[0x61, 0xD83D]).append(&JsStr::from_units(&[0xDE00, 0x62]));
        assert!(!joined.has_lone());
        assert_eq!(joined.as_str(), "a\u{1F600}b");
        assert_eq!(joined.units(), 4);
        let apart = JsStr::from_units(&[0xDE00]).append(&JsStr::from_units(&[0xD83D]));
        assert!(apart.has_lone());
        assert_eq!(apart.units(), 2);
        assert_eq!((apart.unit_at(0), apart.unit_at(1)), (Some(0xDE00), Some(0xD83D)));
    }

    #[test]
    fn slicing_keeps_lone_halves_and_splits_pairs() {
        let text = JsStr::from("a\u{1F600}b");
        let (head, tail) = (text.slice_units(0, 2), text.slice_units(2, 4));
        assert_eq!((head.unit_at(1), tail.unit_at(0)), (Some(0xD83D), Some(0xDE00)));
        assert!(head.has_lone() && tail.has_lone());
        assert_eq!(head.append(&tail), text);
        assert_eq!(JsStr::from_units(&[0x61, 0xDC00, 0x62]).find_units(&JsStr::from_units(&[0xDC00]), 0), Some(1));
    }
}
