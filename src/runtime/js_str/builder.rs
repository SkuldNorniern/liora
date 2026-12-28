use super::{JsStr, LONGEST, REFUSED, TOO_LONG};

/// A text put together piece by piece. Once it would pass [`LONGEST`] it is refused and holds
/// nothing, so pieces that repeat cannot use up the memory.
#[derive(Default)]
pub struct TextBuilder {
    text: String,
    full: bool,
    /// The lone surrogates in `text`: the byte of the U+FFFD and the unit.
    lone: Vec<(u32, u16)>,
}

impl TextBuilder {
    pub fn push(&mut self, piece: &str) {
        if self.fits(piece.len()) {
            self.text.push_str(piece);
        }
    }

    fn fits(&mut self, more: usize) -> bool {
        if self.full {
            return false;
        }
        if self.text.len() + more > LONGEST {
            REFUSED.set(Some(TOO_LONG));
            *self = TextBuilder { text: String::new(), full: true, lone: Vec::new() };
            return false;
        }
        true
    }

    /// Adds a text, lone surrogates and all.
    pub fn push_js(&mut self, piece: &JsStr) {
        self.push_range(piece, 0, piece.bytes());
    }

    /// Adds the bytes from `start` to `end` of a text, which are on character boundaries.
    pub fn push_range(&mut self, piece: &JsStr, start: usize, end: usize) {
        if start >= end || !self.fits(end - start) {
            return;
        }
        let mut text = &piece.as_str()[start..end];
        if !piece.has_lone() {
            self.text.push_str(text);
            return;
        }
        let mut lone: Vec<(u32, u16)> = piece
            .with_lone(|all| all.iter().filter(|&&(at, _)| at as usize >= start && (at as usize) < end).map(|&(at, unit)| (at - start as u32, unit)).collect());
        if let Some(&(0, low)) = lone.first()
            && (0xDC00..0xE000).contains(&low)
            && self.ends_with_high()
        {
            self.join(low);
            text = &text[3..];
            lone.remove(0);
            lone.iter_mut().for_each(|entry| entry.0 -= 3);
            let base = self.text.len() as u32;
            self.text.push_str(text);
            self.lone.extend(lone.into_iter().map(|(at, unit)| (at + base, unit)));
            return;
        }
        let base = self.text.len() as u32;
        self.text.push_str(text);
        self.lone.extend(lone.into_iter().map(|(at, unit)| (at + base, unit)));
    }

    fn ends_with_high(&self) -> bool {
        self.lone.last().is_some_and(|&(at, unit)| at as usize + 3 == self.text.len() && unit < 0xDC00)
    }

    /// Replaces the lone high surrogate at the end with the character it makes with `low`.
    fn join(&mut self, low: u16) {
        let (at, high) = self.lone.pop().unwrap_or_default();
        self.text.truncate(at as usize);
        let point = 0x10000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
        self.text.push(char::from_u32(point).unwrap_or('\u{FFFD}'));
    }

    /// Adds one UTF-16 unit.
    pub fn push_unit(&mut self, unit: u16) {
        if !(0xD800..0xE000).contains(&unit) {
            let mut utf8 = [0; 4];
            let character = char::from_u32(u32::from(unit)).unwrap_or('\u{FFFD}');
            self.push(character.encode_utf8(&mut utf8));
            return;
        }
        if !self.fits(4) {
            return;
        }
        if unit >= 0xDC00 && self.ends_with_high() {
            self.join(unit);
            return;
        }
        self.lone.push((self.text.len() as u32, unit));
        self.text.push('\u{FFFD}');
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
        self.lone.truncate(self.lone.partition_point(|&(at, _)| (at as usize) < len));
    }

    /// The text, in which a lone surrogate is U+FFFD.
    pub fn finish(self) -> String {
        self.text
    }

    pub fn finish_js(self) -> JsStr {
        if self.lone.is_empty() {
            return JsStr::from(self.text);
        }
        JsStr::build([&self.text, ""], false, self.lone, 0, false)
    }
}
