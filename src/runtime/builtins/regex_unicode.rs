//! Unicode property escapes (`\p{...}` and `\P{...}`) for regular expressions.
//! The data comes from `regex_unicode_tables`, generated from the Unicode
//! Character Database by `utils/unicode/gen_regex_props.sh`.

use super::regex_unicode_tables as tables;

#[derive(Clone, Copy, Debug)]
pub enum Property {
    Any,
    Ascii,
    Assigned,
    /// General categories, as a bit set over `tables::GENERAL_CATEGORIES`.
    General(u32),
    /// `Script=` or `sc=`: an index into `tables::SCRIPT_NAMES`.
    Script(u8),
    /// `Script_Extensions=` or `scx=`.
    ScriptExtensions(u8),
    /// A binary property's sorted, disjoint ranges.
    Binary(&'static [(u32, u32)]),
}

/// The property a `\p{name}` escape names, if there is one.
pub fn parse(name: &str) -> Option<Property> {
    if let Some((key, value)) = name.split_once('=') {
        return match key {
            "General_Category" | "gc" => general(value),
            "Script" | "sc" => script_index(value).map(Property::Script),
            "Script_Extensions" | "scx" => script_index(value).map(Property::ScriptExtensions),
            _ => None,
        };
    }
    general(name).or_else(|| match name {
        "Any" => Some(Property::Any),
        "ASCII" => Some(Property::Ascii),
        "Assigned" => Some(Property::Assigned),
        _ => {
            // A short alias (`AHex`) names its long binary property.
            let long = tables::BINARY_ALIASES.iter().find(|(alias, _)| *alias == name).map_or(name, |(_, long)| *long);
            tables::BINARY_PROPERTIES.iter().find(|(prop, _)| *prop == long).map(|(_, ranges)| Property::Binary(ranges))
        }
    })
}

fn general(value: &str) -> Option<Property> {
    let categories: &[&str] = match value {
        "L" | "Letter" => &["Lu", "Ll", "Lt", "Lm", "Lo"],
        "LC" | "Cased_Letter" => &["Lu", "Ll", "Lt"],
        "Lu" | "Uppercase_Letter" => &["Lu"],
        "Ll" | "Lowercase_Letter" => &["Ll"],
        "Lt" | "Titlecase_Letter" => &["Lt"],
        "Lm" | "Modifier_Letter" => &["Lm"],
        "Lo" | "Other_Letter" => &["Lo"],
        "M" | "Mark" | "Combining_Mark" => &["Mn", "Mc", "Me"],
        "Mn" | "Nonspacing_Mark" => &["Mn"],
        "Mc" | "Spacing_Mark" => &["Mc"],
        "Me" | "Enclosing_Mark" => &["Me"],
        "N" | "Number" => &["Nd", "Nl", "No"],
        "Nd" | "Decimal_Number" => &["Nd"],
        "Nl" | "Letter_Number" => &["Nl"],
        "No" | "Other_Number" => &["No"],
        "P" | "Punctuation" => &["Pc", "Pd", "Ps", "Pe", "Pi", "Pf", "Po"],
        "Pc" | "Connector_Punctuation" => &["Pc"],
        "Pd" | "Dash_Punctuation" => &["Pd"],
        "Ps" | "Open_Punctuation" => &["Ps"],
        "Pe" | "Close_Punctuation" => &["Pe"],
        "Pi" | "Initial_Punctuation" => &["Pi"],
        "Pf" | "Final_Punctuation" => &["Pf"],
        "Po" | "Other_Punctuation" => &["Po"],
        "S" | "Symbol" => &["Sm", "Sc", "Sk", "So"],
        "Sm" | "Math_Symbol" => &["Sm"],
        "Sc" | "Currency_Symbol" => &["Sc"],
        "Sk" | "Modifier_Symbol" => &["Sk"],
        "So" | "Other_Symbol" => &["So"],
        "Z" | "Separator" => &["Zs", "Zl", "Zp"],
        "Zs" | "Space_Separator" => &["Zs"],
        "Zl" | "Line_Separator" => &["Zl"],
        "Zp" | "Paragraph_Separator" => &["Zp"],
        "C" | "Other" => &["Cc", "Cf", "Cs", "Co", "Cn"],
        "Cc" | "Control" => &["Cc"],
        "Cf" | "Format" => &["Cf"],
        "Cs" | "Surrogate" => &["Cs"],
        "Co" | "Private_Use" => &["Co"],
        "Cn" | "Unassigned" => &["Cn"],
        _ => return None,
    };
    let mut mask = 0u32;
    for category in categories {
        let index = tables::GENERAL_CATEGORIES.iter().position(|known| known == category)?;
        mask |= 1 << index;
    }
    Some(Property::General(mask))
}

/// A script by its short or long name (`Latn`, `Latin`).
fn script_index(value: &str) -> Option<u8> {
    tables::SCRIPT_NAMES
        .iter()
        .position(|(short, long)| *short == value || *long == value)
        .map(|index| index as u8)
}

fn lookup<T: Copy>(table: &[(u32, u32, T)], cp: u32) -> Option<T> {
    let index = table.partition_point(|(_, end, _)| *end < cp);
    table.get(index).filter(|(start, _, _)| *start <= cp).map(|(_, _, value)| *value)
}

fn general_category(cp: u32) -> Option<usize> {
    lookup(tables::GENERAL_CATEGORY, cp).map(usize::from)
}

fn script_of(cp: u32) -> Option<u8> {
    lookup(tables::SCRIPTS, cp)
}

fn in_ranges(ranges: &[(u32, u32)], cp: u32) -> bool {
    let index = ranges.partition_point(|(_, end)| *end < cp);
    ranges.get(index).is_some_and(|(start, _)| *start <= cp)
}

/// Whether the code point `c` has the property.
pub fn matches(property: Property, c: char) -> bool {
    let cp = c as u32;
    match property {
        Property::Any => true,
        Property::Ascii => cp < 0x80,
        Property::Assigned => general_category(cp).is_some_and(|i| tables::GENERAL_CATEGORIES[i] != "Cn"),
        Property::General(mask) => general_category(cp).is_some_and(|i| mask & (1 << i) != 0),
        Property::Script(script) => script_of(cp) == Some(script),
        Property::ScriptExtensions(script) => {
            let extensions = lookup(tables::SCRIPT_EXTENSIONS, cp);
            match extensions {
                Some(list) => list.contains(&script),
                None => script_of(cp) == Some(script),
            }
        }
        Property::Binary(ranges) => in_ranges(ranges, cp),
    }
}
