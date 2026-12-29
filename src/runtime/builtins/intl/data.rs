//! Sections of the generated data files, read in place.
use std::sync::OnceLock;

pub struct File {
    text: &'static str,
    index: OnceLock<Vec<(&'static str, &'static str)>>,
}

#[derive(Clone, Copy)]
pub struct Section(&'static str);

impl File {
    pub const fn new(text: &'static str) -> File {
        File { text, index: OnceLock::new() }
    }

    pub fn section(&'static self, name: &str) -> Section {
        let index = self.index.get_or_init(|| {
            let text = self.text;
            let mut starts: Vec<(usize, usize)> = Vec::new();
            let mut at = 0;
            for line in text.split_inclusive('\n') {
                if line.starts_with('@') {
                    starts.push((at, at + line.len()));
                }
                at += line.len();
            }
            let mut out = Vec::new();
            for (i, (start, body)) in starts.iter().enumerate() {
                let end = starts.get(i + 1).map_or(text.len(), |next| next.0);
                out.push((text[*start + 1..*body].trim_end(), &text[*body..end]));
            }
            out
        });
        index.iter().find(|(n, _)| *n == name).map_or(Section(""), |(_, body)| Section(body))
    }
}

impl Section {
    pub fn get(&self, key: &str) -> Option<&'static str> {
        let text = self.0;
        let (mut low, mut high) = (0, text.len());
        while low < high {
            let mid = (low + high) / 2;
            let bytes = text.as_bytes();
            let start = bytes[..mid].iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
            let end = bytes[start..].iter().position(|b| *b == b'\n').map_or(text.len(), |i| start + i);
            let line = &text[start..end];
            let (k, v) = line.split_once('\t').unwrap_or((line, ""));
            match k.cmp(key) {
                std::cmp::Ordering::Equal => return Some(v),
                std::cmp::Ordering::Less => low = end + 1,
                std::cmp::Ordering::Greater => high = start,
            }
        }
        None
    }

    pub fn lines(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.0.lines().filter_map(|line| line.split_once('\t'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static FILE: File = File::new("@a\nb\t1\nd\t2\n@b\nx\ty\n");

    #[test]
    fn finds_keys_in_their_own_section() {
        assert_eq!(FILE.section("a").get("d"), Some("2"));
        assert_eq!(FILE.section("a").get("b"), Some("1"));
        assert_eq!(FILE.section("a").get("x"), None);
        assert_eq!(FILE.section("b").get("x"), Some("y"));
        assert_eq!(FILE.section("c").get("x"), None);
    }
}
