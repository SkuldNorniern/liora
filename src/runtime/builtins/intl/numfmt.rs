//! `Intl.NumberFormat`: a number to its parts.
use super::decimal::{Dec, Mode, Value};
use super::plural::{self, Operands, NUMBERS};

const N: char = '\u{1}';
const C: char = '\u{2}';
const P: char = '\u{3}';
const MINUS: char = '\u{4}';
const PLUS: char = '\u{5}';
const NUMERATOR: char = '\u{6}';

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Style {
    Decimal,
    Percent,
    Currency,
    Unit,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Notation {
    Standard,
    Scientific,
    Engineering,
    Compact,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Rounding {
    Fraction,
    Significant,
    More,
    Less,
    Compact,
}

#[derive(Clone, Debug)]
pub struct Config {
    templates: std::cell::RefCell<std::collections::HashMap<(&'static str, &'static str), &'static str>>,
    sym: std::cell::OnceCell<std::rc::Rc<Symbols>>,
    pub locale: String,
    pub nu: String,
    pub style: Style,
    pub currency: String,
    pub currency_display: String,
    pub accounting: bool,
    pub unit: String,
    pub unit_display: String,
    pub notation: Notation,
    pub long_compact: bool,
    pub sign: String,
    pub grouping: String,
    pub min_int: usize,
    pub min_fd: usize,
    pub max_fd: usize,
    pub min_sd: usize,
    pub max_sd: usize,
    pub mode: Mode,
    pub increment: u32,
    pub rounding: Rounding,
    pub strip_zero: bool,
}

impl Config {
    pub fn parse(text: &str) -> Config {
        let mut c = Config {
            templates: Default::default(),
            sym: std::cell::OnceCell::new(),
            locale: "en".into(),
            nu: "latn".into(),
            style: Style::Decimal,
            currency: String::new(),
            currency_display: "symbol".into(),
            accounting: false,
            unit: String::new(),
            unit_display: "short".into(),
            notation: Notation::Standard,
            long_compact: false,
            sign: "auto".into(),
            grouping: "auto".into(),
            min_int: 1,
            min_fd: 0,
            max_fd: 3,
            min_sd: 1,
            max_sd: 21,
            mode: Mode::HalfExpand,
            increment: 1,
            rounding: Rounding::Fraction,
            strip_zero: false,
        };
        for pair in text.split(';') {
            let Some((k, v)) = pair.split_once('=') else { continue };
            let num = || v.parse::<usize>().unwrap_or(0);
            match k {
                "loc" => c.locale = v.into(),
                "nu" => c.nu = v.into(),
                "style" => {
                    c.style = match v {
                        "percent" => Style::Percent,
                        "currency" => Style::Currency,
                        "unit" => Style::Unit,
                        _ => Style::Decimal,
                    }
                }
                "cur" => c.currency = v.into(),
                "cd" => c.currency_display = v.into(),
                "cs" => c.accounting = v == "accounting",
                "unit" => c.unit = v.into(),
                "ud" => c.unit_display = v.into(),
                "not" => {
                    c.notation = match v {
                        "scientific" => Notation::Scientific,
                        "engineering" => Notation::Engineering,
                        "compact" => Notation::Compact,
                        _ => Notation::Standard,
                    }
                }
                "cdisp" => c.long_compact = v == "long",
                "sign" => c.sign = v.into(),
                "grp" => c.grouping = v.into(),
                "mini" => c.min_int = num(),
                "minf" => c.min_fd = num(),
                "maxf" => c.max_fd = num(),
                "mins" => c.min_sd = num(),
                "maxs" => c.max_sd = num(),
                "rm" => c.mode = Mode::parse(v).unwrap_or(Mode::HalfExpand),
                "ri" => c.increment = v.parse().unwrap_or(1),
                "rt" => {
                    c.rounding = match v {
                        "significant" => Rounding::Significant,
                        "more" => Rounding::More,
                        "less" => Rounding::Less,
                        "compact" => Rounding::Compact,
                        _ => Rounding::Fraction,
                    }
                }
                "tz" => c.strip_zero = v == "strip",
                _ => {}
            }
        }
        c
    }

    fn pattern_key(&self) -> &'static str {
        match (self.style, self.accounting) {
            (Style::Percent, _) => "percent",
            (Style::Currency, true) => "accounting",
            (Style::Currency, false) => "currency",
            _ => "decimal",
        }
    }

    fn language(&self) -> &str {
        self.locale.split('-').next().unwrap_or("en")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub kind: &'static str,
    pub value: String,
    pub source: u8,
}

fn part(kind: &'static str, value: impl Into<String>) -> Part {
    Part { kind, value: value.into(), source: 0 }
}

pub fn get(kind: &str, locale: &str, key: &str) -> Option<&'static str> {
    let section = NUMBERS.section(kind);
    let mut tag = locale.to_string();
    for _ in 0..6 {
        if let Some(v) = section.get(&format!("{tag}/{key}")) {
            return if v == "\0" { None } else { Some(v) };
        }
        tag = NUMBERS.section("nparent").get(&tag)?.to_string();
    }
    None
}

#[derive(Debug)]
struct Symbols {
    decimal: String,
    group: String,
    plus: String,
    minus: String,
    percent: String,
    exp: String,
    exp_minus: String,
    inf: String,
    nan: String,
    digits: Vec<char>,
}

fn symbols(cfg: &Config) -> std::rc::Rc<Symbols> {
    cfg.sym.get_or_init(|| std::rc::Rc::new(build_symbols(cfg))).clone()
}

pub fn decimal_symbol(locale: &str, nu: &str) -> String {
    let cfg = Config::parse(&format!("loc={locale};nu={nu}"));
    symbols(&cfg).decimal.clone()
}

fn build_symbols(cfg: &Config) -> Symbols {
    let own = |k: &str, d: &str| get("nsym", &cfg.locale, k).unwrap_or(d).to_string();
    let default_nu = get("nsym", &cfg.locale, "nu").unwrap_or("latn");
    let mut s = Symbols {
        decimal: own("d", "."),
        group: own("g", ","),
        plus: own("+", "+"),
        minus: own("-", "-"),
        percent: own("%", "%"),
        exp: own("e", "E"),
        exp_minus: own("e-", "-"),
        inf: own("i", "∞"),
        nan: own("n", "NaN"),
        digits: "0123456789".chars().collect(),
    };
    if cfg.nu != default_nu {
        if let Some(row) = NUMBERS.section("nunsym").get(&format!("{}/{}", cfg.language(), cfg.nu)).or_else(|| NUMBERS.section("nusym").get(&cfg.nu)) {
            let f: Vec<&str> = row.split('\u{1f}').collect();
            if f.len() == 5 {
                s.decimal = f[0].into();
                s.group = f[1].into();
                s.minus = f[2].into();
                s.plus = f[3].into();
                s.percent = f[4].into();
            }
        }
    }
    if cfg.nu != "latn" {
        if let Some(d) = NUMBERS.section("nudigits").get(&cfg.nu) {
            s.digits = d.chars().collect();
        }
    }
    s
}

fn is_symbol_char(c: char) -> bool {
    NUMBERS.section("ncsc").get("list").is_some_and(|list| list.contains(c))
}

fn operands(int: &str, frac: &str, exponent: u32) -> Operands {
    Operands::from_digits(int, frac, exponent)
}

fn unscaled_operands(digits: &Digits, exponent: i64) -> plural::Operands {
    let shift = exponent.max(0) as usize;
    let mut all = format!("{}{}", digits.int, digits.frac);
    let point = digits.int.len() + shift;
    if all.len() < point {
        all.push_str(&"0".repeat(point - all.len()));
    }
    let (int, frac) = all.split_at(point);
    operands(int, frac, exponent as u32)
}

fn pad_start(int: &str, width: usize) -> String {
    format!("{}{int}", "0".repeat(width.saturating_sub(int.len())))
}

struct Digits {
    int: String,
    frac: String,
    zero: bool,
}

fn round_digits(cfg: &Config, d: &Dec, compact_scaled: bool) -> Digits {
    let magnitude = d.magnitude();
    let by_fraction = |d: &Dec, min: usize, max: usize| {
        let mut r = d.clone();
        r.round(-(max as i64), cfg.increment, cfg.mode);
        let (i, mut f) = r.plain();
        while f.len() > min && f.ends_with('0') {
            f.pop();
        }
        while f.len() < min {
            f.push('0');
        }
        (r, i, f)
    };
    let by_significant = |d: &Dec, min: usize, max: usize| {
        let mut r = d.clone();
        r.round(magnitude - max as i64 + 1, 1, cfg.mode);
        let (i, mut f) = r.plain();
        let mag = if r.is_zero() { 0 } else { r.magnitude() };
        let need = (min as i64 - mag - 1).max(0) as usize;
        while f.len() > need && f.ends_with('0') {
            f.pop();
        }
        while f.len() < need {
            f.push('0');
        }
        (r, i, f)
    };
    let (r, i, f) = match cfg.rounding {
        Rounding::Fraction => by_fraction(d, cfg.min_fd, cfg.max_fd),
        Rounding::Significant => by_significant(d, cfg.min_sd, cfg.max_sd),
        Rounding::More | Rounding::Less => {
            let s_mag = magnitude - cfg.max_sd as i64 + 1;
            let f_mag = -(cfg.max_fd as i64);
            let use_sig = if cfg.rounding == Rounding::More { s_mag <= f_mag } else { s_mag > f_mag };
            if use_sig { by_significant(d, cfg.min_sd, cfg.max_sd) } else { by_fraction(d, cfg.min_fd, cfg.max_fd) }
        }
        Rounding::Compact => {
            let (whole, _) = d.plain();
            if compact_scaled && whole.len() >= 2 && whole != "0" {
                by_fraction(d, 0, 0)
            } else {
                by_significant(d, 1, 2)
            }
        }
    };
    let mut f = f;
    if cfg.strip_zero && f.bytes().all(|b| b == b'0') {
        f.clear();
    }
    Digits { int: i, frac: f, zero: r.is_zero() }
}

fn group_sizes(cfg: &Config) -> (usize, usize, usize) {
    let sizes = get("npat", &cfg.locale, &format!("{}.gs", cfg.pattern_key())).or_else(|| get("nsym", &cfg.locale, "gs")).unwrap_or("3;3");
    let (p, s) = sizes.split_once(';').unwrap_or(("3", "3"));
    let mg = get("nsym", &cfg.locale, "mg").unwrap_or("1").parse().unwrap_or(1);
    (p.parse().unwrap_or(3), s.parse().unwrap_or(3), mg)
}

fn grouped(cfg: &Config, int: &str) -> Vec<String> {
    let (primary, secondary, min) = group_sizes(cfg);
    let minimum = match cfg.grouping.as_str() {
        "false" => return vec![int.to_string()],
        "always" => 1,
        "min2" => 2,
        _ => min,
    };
    let len = int.chars().count();
    if len < primary + minimum {
        return vec![int.to_string()];
    }
    let chars: Vec<char> = int.chars().collect();
    let mut groups = Vec::new();
    let mut end = chars.len();
    let mut size = primary;
    while end > 0 {
        let start = end.saturating_sub(size);
        groups.push(chars[start..end].iter().collect::<String>());
        end = start;
        size = secondary;
    }
    groups.reverse();
    groups
}

fn number_parts(cfg: &Config, sym: &Symbols, digits: &Digits) -> Vec<Part> {
    let map = |text: &str| -> String { text.chars().map(|c| if c.is_ascii_digit() { sym.digits[(c as u8 - b'0') as usize] } else { c }).collect() };
    let int = pad_start(&digits.int, cfg.min_int);
    let mut out = Vec::new();
    for (i, g) in grouped(cfg, &int).iter().enumerate() {
        if i > 0 {
            out.push(part("group", sym.group.clone()));
        }
        out.push(part("integer", map(g)));
    }
    if !digits.frac.is_empty() {
        out.push(part("decimal", sym.decimal.clone()));
        out.push(part("fraction", map(&digits.frac)));
    }
    out
}

fn text_parts(text: &str, kind: &'static str) -> Vec<Part> {
    let edge = |c: char| c.is_whitespace() || is_mark(c);
    let core = text.trim_matches(edge);
    if core.is_empty() {
        return literal_parts(text);
    }
    let start = text.len() - text.trim_start_matches(edge).len();
    let end = text.trim_end_matches(edge).len();
    let mut out = literal_parts(&text[..start]);
    out.push(part(kind, core));
    out.extend(literal_parts(&text[end..]));
    out
}

fn is_mark(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}')
}

fn symbol_parts(kind: &'static str, text: &str) -> Vec<Part> {
    let core = text.trim_matches(is_mark);
    let start = text.len() - text.trim_start_matches(is_mark).len();
    let end = text.trim_end_matches(is_mark).len();
    if core.is_empty() {
        return literal_parts(text);
    }
    let mut out = literal_parts(&text[..start]);
    out.push(part(kind, core));
    out.extend(literal_parts(&text[end..]));
    out
}

fn literal_parts(text: &str) -> Vec<Part> {
    if text.is_empty() { Vec::new() } else { vec![part("literal", text)] }
}

fn expand(template: &str, number: &[Part], cfg_syms: &Symbols, currency: &[Part], out: &mut Vec<Part>) {
    let mut literal = String::new();
    for c in template.chars() {
        let special = matches!(c, N | C | P | MINUS | PLUS);
        if special && !literal.is_empty() {
            out.extend(literal_parts(&std::mem::take(&mut literal)));
        }
        match c {
            N => out.extend(number.iter().cloned()),
            C => out.extend(currency.iter().cloned()),
            P => out.extend(symbol_parts("percentSign", &cfg_syms.percent)),
            MINUS => out.extend(symbol_parts("minusSign", &cfg_syms.minus)),
            PLUS => out.extend(symbol_parts("plusSign", &cfg_syms.plus)),
            _ => literal.push(c),
        }
    }
    out.extend(literal_parts(&literal));
}

fn category(cfg: &Config, digits: &Digits, exponent: u32) -> &'static str {
    plural::select(&cfg.locale, false, &operands(&digits.int, &digits.frac, exponent))
}

fn compact_pattern(cfg: &Config, k: i64, cat: &str) -> Option<&'static str> {
    let w = if cfg.long_compact { 'l' } else { 's' };
    get("ncpt", &cfg.locale, &format!("{w}.{k}.{cat}")).or_else(|| get("ncpt", &cfg.locale, &format!("{w}.{k}.other")))
}

fn cat_char(cat: &str) -> char {
    match cat {
        "zero" => 'z',
        "one" => 'o',
        "two" => 't',
        "few" => 'f',
        "many" => 'm',
        _ => 'x',
    }
}

fn unit_index(unit: &str) -> Option<String> {
    let list = NUMBERS.section("nunits").get("list")?;
    let at = list.split(',').position(|u| u == unit)?;
    Some(format!("{:0>2}", radix36(at)))
}

fn radix36(mut n: usize) -> String {
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(std::char::from_digit((n % 36) as u32, 36).unwrap_or('0'));
        n /= 36;
    }
    out.iter().rev().collect()
}

fn cached_template(cfg: &Config, family: &'static str, mode: &'static str) -> &'static str {
    if let Some(found) = cfg.templates.borrow().get(&(family, mode)) {
        return found;
    }
    let found = numbering_pattern(cfg, &format!("{family}.{mode}")).unwrap_or(match mode {
        "neg" => "\u{4}\u{1}",
        "plus" => "\u{5}\u{1}",
        _ => "\u{1}",
    });
    cfg.templates.borrow_mut().insert((family, mode), found);
    found
}

fn numbering_pattern(cfg: &Config, key: &str) -> Option<&'static str> {
    if (cfg.nu == "arab" || cfg.nu == "arabext") && get("nsym", &cfg.locale, "nu") != Some(cfg.nu.as_str()) {
        let own = NUMBERS.section("nunpat");
        let language = cfg.language();
        if let Some(found) = own.get(&format!("{language}/{}/{key}", cfg.nu)) {
            return Some(found);
        }
        if own.get(&format!("{language}/{}", cfg.nu)).is_none() {
            if let Some(found) = own.get(&format!("{}/{key}", cfg.nu)) {
                return Some(found);
            }
        }
    }
    get("npat", &cfg.locale, key)
}

fn compact_any(cfg: &Config, k: i64) -> Option<&'static str> {
    ["other", "many", "one", "few", "two", "zero"].iter().find_map(|cat| compact_pattern(cfg, k, cat))
}

fn unit_template(cfg: &Config, cat: &str) -> Option<String> {
    let widths: &[char] = if cfg.unit_display == "narrow" { &['n', 's'] } else if cfg.unit_display == "long" { &['l'] } else { &['s'] };
    let find = |key: &str, cat: &str| -> Option<&'static str> {
        for w in widths {
            for c in [cat_char(cat), 'x'] {
                if let Some(t) = get("nun", &cfg.locale, &format!("{w}{key}{c}")) {
                    return Some(t);
                }
            }
        }
        None
    };
    let single = |unit: &str| unit_index(unit).and_then(|i| find(&i, cat));
    if let Some(i) = unit_index(&cfg.unit) {
        if let Some(t) = find(&i, cat) {
            return Some(t.to_string());
        }
    }
    let (a, b) = cfg.unit.split_once("-per-")?;
    if let (Some(ia), Some(ib)) = (unit_index(a), unit_index(b)) {
        if let Some(t) = find(&format!("{ia}{ib}"), cat) {
            return Some(t.to_string());
        }
        let numerator = single(a)?;
        for w in widths {
            if let Some(per) = get("nun", &cfg.locale, &format!("{w}{ib}p")) {
                return Some(per.replace(NUMERATOR, numerator));
            }
        }
    }
    None
}

fn currency_text(cfg: &Config, cat: &str) -> String {
    let code = &cfg.currency;
    match cfg.currency_display.as_str() {
        "code" => code.clone(),
        "name" => get("ncnm", &cfg.locale, &format!("{code}{}", cat_char(cat))).or_else(|| get("ncnm", &cfg.locale, &format!("{code}x"))).unwrap_or(code).to_string(),
        "narrowSymbol" => get("ncsy", &cfg.locale, &format!("n.{code}")).or_else(|| get("ncsy", &cfg.locale, &format!("s.{code}"))).unwrap_or(code).to_string(),
        _ => get("ncsy", &cfg.locale, &format!("s.{code}")).unwrap_or(code).to_string(),
    }
}

struct Body {
    number: Vec<Part>,
    zero: bool,
    category: &'static str,
    ops: plural::Operands,
}

fn body(cfg: &Config, sym: &Symbols, dec: &Dec) -> Body {
    let mut d = dec.clone();
    if cfg.style == Style::Percent {
        d.shift(2);
    }
    match cfg.notation {
        Notation::Scientific | Notation::Engineering => {
            let engineering = cfg.notation == Notation::Engineering;
            let mut exponent = if d.is_zero() { 0 } else { d.magnitude() };
            if engineering {
                exponent -= exponent.rem_euclid(3);
            }
            let mut digits;
            loop {
                let mut m = d.clone();
                m.shift(-exponent);
                digits = round_digits(cfg, &m, false);
                let limit = if engineering { 3 } else { 1 };
                if digits.int.len() > limit && digits.int != "0" && !d.is_zero() {
                    exponent += if engineering { 3 } else { 1 };
                    continue;
                }
                break;
            }
            let mut number = number_parts(cfg, sym, &digits);
            number.push(part("exponentSeparator", sym.exp.clone()));
            if exponent < 0 {
                number.push(part("exponentMinusSign", sym.exp_minus.clone()));
            }
            let e: String = exponent.abs().to_string().chars().map(|c| sym.digits[(c as u8 - b'0') as usize]).collect();
            number.push(part("exponentInteger", e));
            Body { number, zero: digits.zero, category: category(cfg, &digits, 0), ops: operands(&digits.int, &digits.frac, 0) }
        }
        Notation::Compact => {
            let mut k = if d.is_zero() { 0 } else { d.magnitude() };
            loop {
                let top = get("ncpt", &cfg.locale, &format!("{}.max", if cfg.long_compact { 'l' } else { 's' })).and_then(|v| v.parse::<i64>().ok()).unwrap_or(14);
                let clamped = k.min(top);
                let Some(pattern) = (clamped >= 3).then(|| compact_any(cfg, clamped)).flatten() else {
                    let digits = round_digits(cfg, &d, true);
                    if !d.is_zero() && digits.int != "0" && digits.int.len() as i64 > k + 1 && k < top {
                        k += 1;
                        continue;
                    }
                    return Body { number: number_parts(cfg, sym, &digits), zero: digits.zero, category: category(cfg, &digits, 0), ops: operands(&digits.int, &digits.frac, 0) };
                };
                let zeros = pattern.chars().filter(|c| *c == '0').count() as i64;
                let divisor = clamped - (zeros - 1);
                let mut m = d.clone();
                m.shift(-divisor);
                let digits = round_digits(cfg, &m, true);
                if digits.int.len() as i64 > zeros && digits.int != "0" && k < top {
                    k += 1;
                    continue;
                }
                let cat = category(cfg, &digits, divisor as u32);
                let chosen = compact_pattern(cfg, clamped, cat).unwrap_or(pattern);
                let bare = cfg.long_compact && clamped == 3 && digits.int == "1" && digits.frac.is_empty() && matches!(cfg.locale.split('-').next(), Some("fr" | "it"));
                if bare {
                    return Body { number: text_parts("mille", "compact"), zero: false, category: cat, ops: unscaled_operands(&digits, divisor) };
                }
                let number = number_parts(cfg, sym, &digits);
                let mut out = Vec::new();
                let (before, after) = match chosen.find('0') {
                    Some(at) => {
                        let end = chosen.rfind('0').unwrap_or(at) + 1;
                        (&chosen[..at], &chosen[end..])
                    }
                    None => ("", chosen),
                };
                out.extend(text_parts(before, "compact"));
                out.extend(number);
                out.extend(text_parts(after, "compact"));
                return Body { number: out, zero: digits.zero, category: cat, ops: unscaled_operands(&digits, divisor) };
            }
        }
        Notation::Standard => {
            let digits = round_digits(cfg, &d, false);
            Body { number: number_parts(cfg, sym, &digits), zero: digits.zero, category: category(cfg, &digits, 0), ops: operands(&digits.int, &digits.frac, 0) }
        }
    }
}

pub fn format_to_parts(cfg: &Config, value: &Value) -> Vec<Part> {
    format_inner(cfg, value, None).0
}

fn format_inner(cfg: &Config, value: &Value, force: Option<&'static str>) -> (Vec<Part>, &'static str) {
    let sym = symbols(cfg);
    let (negative, special, dec) = match value {
        Value::NaN => (false, Some(("nan", sym.nan.clone())), Dec::zero()),
        Value::Infinity(n) => (*n, Some(("infinity", sym.inf.clone())), Dec::zero()),
        Value::Finite(d) => (d.negative, None, d.clone()),
    };
    let mut b = match &special {
        Some((kind, text)) => Body { number: vec![part(kind, text.clone())], zero: false, category: "other", ops: plural::Operands::default() },
        None => body(cfg, &sym, &dec),
    };
    if let Some(category) = force {
        b.category = category;
    }
    let category = b.category;
    let is_nan = matches!(value, Value::NaN);
    let sign = match cfg.sign.as_str() {
        "never" => None,
        "always" => Some(negative && !is_nan),
        "exceptZero" => (!(b.zero && special.is_none()) && !is_nan).then_some(negative),
        "negative" => (negative && !(b.zero && special.is_none()) && !is_nan).then_some(true),
        _ => (negative && !is_nan).then_some(true),
    };
    let style_key = cfg.pattern_key();
    let mode = match sign {
        None => "pos",
        Some(true) => "neg",
        Some(false) => "plus",
    };
    let mut out = Vec::new();
    match cfg.style {
        Style::Unit => {
            let template = unit_template(cfg, b.category).unwrap_or_else(|| format!("{N} {}", cfg.unit));
            let outer = cached_template(cfg, "decimal", mode);
            let mut signed = Vec::new();
            expand(outer, &b.number, &sym, &[], &mut signed);
            for (i, seg) in template.split(N).enumerate() {
                if i > 0 {
                    out.extend(signed.iter().cloned());
                }
                out.extend(text_parts(seg, "unit"));
            }
        }
        Style::Currency if cfg.currency_display == "name" => {
            let pattern = get("npat", &cfg.locale, "name").unwrap_or("\u{1} \u{2}");
            let name = currency_text(cfg, b.category);
            let mut inner = Vec::new();
            expand(pattern, &b.number, &sym, &[part("currency", name)], &mut inner);
            let outer = cached_template(cfg, "decimal", mode);
            expand(outer, &inner, &sym, &[], &mut out);
        }
        _ => {
            let template = cached_template(cfg, style_key, mode);
            let currency = if cfg.style == Style::Currency { vec![part("currency", currency_text(cfg, b.category))] } else { Vec::new() };
            let mut template = template.to_string();
            if cfg.style == Style::Currency && cfg.currency_display != "name" {
                template = apply_spacing(&template, &currency[0].value, &b.number);
            }
            expand(&template, &b.number, &sym, &currency, &mut out);
        }
    }
    let mut merged: Vec<Part> = Vec::with_capacity(out.len());
    for p in out {
        match merged.last_mut() {
            Some(last) if last.kind == "literal" && p.kind == "literal" => last.value.push_str(&p.value),
            _ => merged.push(p),
        }
    }
    (merged, category)
}

fn apply_spacing(template: &str, symbol: &str, number: &[Part]) -> String {
    let chars: Vec<char> = template.chars().collect();
    let Some(at) = chars.iter().position(|c| *c == C) else { return template.to_string() };
    let starts_with_digit = number.first().is_some_and(|p| p.kind == "integer");
    let mut out: Vec<char> = Vec::new();
    for (i, c) in chars.iter().enumerate() {
        if i == at {
            if chars.get(i + 1) == Some(&N) && starts_with_digit && symbol.chars().last().is_some_and(|l| !is_symbol_char(l)) {
                out.push(C);
                out.push('\u{a0}');
                continue;
            }
            let ends_with_digit = number.last().is_some_and(|p| matches!(p.kind, "integer" | "fraction" | "exponentInteger"));
            if i > 0 && chars[i - 1] == N && ends_with_digit && symbol.chars().next().is_some_and(|f| !is_symbol_char(f)) {
                out.push('\u{a0}');
            }
        }
        out.push(*c);
    }
    out.into_iter().collect()
}

pub fn select(cfg: &Config, value: &Value, ordinal: bool) -> &'static str {
    let Value::Finite(d) = value else { return "other" };
    if cfg.notation == Notation::Standard {
        let digits = round_digits(cfg, d, false);
        return plural::select(&cfg.locale, ordinal, &operands(&digits.int, &digits.frac, 0));
    }
    let b = body(cfg, &symbols(cfg), d);
    plural::select(&cfg.locale, ordinal, &b.ops)
}

fn is_numeric(kind: &str) -> bool {
    matches!(kind, "integer" | "group" | "decimal" | "fraction" | "exponentSeparator" | "exponentMinusSign" | "exponentInteger" | "nan" | "infinity")
}

#[derive(Default)]
struct Split {
    outer_pre: Vec<Part>,
    mid_pre: Vec<Part>,
    core: Vec<Part>,
    mid_suf: Vec<Part>,
    outer_suf: Vec<Part>,
}

fn split_affixes(cfg: &Config, parts: Vec<Part>) -> Split {
    let outer = |p: &Part| match p.kind {
        "unit" => cfg.unit != "percent",
        "currency" => cfg.currency_display == "name",
        _ => false,
    };
    let first = parts.iter().position(|p| is_numeric(p.kind)).unwrap_or(parts.len());
    let last = parts.iter().rposition(|p| is_numeric(p.kind)).map_or(first, |at| at + 1);
    let mut split = Split::default();
    let prefix = &parts[..first];
    let pre_cut = prefix.iter().rposition(outer).map_or(0, |at| {
        let mut end = at + 1;
        while end < prefix.len() && prefix[end].kind == "literal" {
            end += 1;
        }
        end
    });
    split.outer_pre = prefix[..pre_cut].to_vec();
    split.mid_pre = prefix[pre_cut..].to_vec();
    split.core = parts[first..last].to_vec();
    let suffix = &parts[last..];
    let suf_cut = suffix.iter().position(outer).map_or(suffix.len(), |at| {
        let mut start = at;
        while start > 0 && suffix[start - 1].kind == "literal" {
            start -= 1;
        }
        start
    });
    split.mid_suf = suffix[..suf_cut].to_vec();
    split.outer_suf = suffix[suf_cut..].to_vec();
    split
}

fn tagged(parts: &[Part], source: u8) -> impl Iterator<Item = Part> + '_ {
    parts.iter().cloned().map(move |mut p| {
        p.source = source;
        p
    })
}

fn code_points(parts: &[Part]) -> usize {
    parts.iter().map(|p| p.value.chars().count()).sum()
}

pub fn range_parts(cfg: &Config, from: &Value, to: &Value) -> Vec<Part> {
    let (mut end_parts, category) = format_inner(cfg, to, None);
    let (mut start_parts, _) = format_inner(cfg, from, Some(category));
    if start_parts.iter().map(|p| &p.value).eq(end_parts.iter().map(|p| &p.value)) {
        let sign = NUMBERS.section("napprox").get(cfg.language()).unwrap_or("~");
        let marks = start_parts.iter().take_while(|p| p.kind == "literal" && p.value.chars().all(is_mark)).count();
        start_parts.insert(marks, part("approximatelySign", sign));
        return start_parts;
    }
    let s = split_affixes(cfg, start_parts);
    let e = split_affixes(cfg, end_parts);
    let collapse_outer = s.outer_pre == e.outer_pre && s.outer_suf == e.outer_suf;
    let middle_size = code_points(&s.mid_pre) + code_points(&s.mid_suf);
    let collapse_middle = collapse_outer && s.mid_pre == e.mid_pre && s.mid_suf == e.mid_suf && middle_size > 1;
    let repeat = (!collapse_outer && code_points(&s.outer_pre) + code_points(&s.outer_suf) > 0)
        || (!collapse_middle && middle_size > 0)
        || s.core.iter().any(|p| p.kind.starts_with("exponent"));
    let separator = get("npat", &cfg.locale, "range").map_or("–", |t| t.trim_matches(N));
    let separator = if repeat && !separator.starts_with(' ') { format!(" {} ", separator.trim()) } else { separator.to_string() };
    let mut out = Vec::new();
    if collapse_outer {
        out.extend(tagged(&s.outer_pre, 0));
    }
    if collapse_middle {
        out.extend(tagged(&s.mid_pre, 0));
    }
    for (side, source) in [(&s, 1u8), (&e, 2u8)] {
        if source == 2 {
            out.push(part("literal", separator.clone()));
        }
        if !collapse_outer {
            out.extend(tagged(&side.outer_pre, source));
        }
        if !collapse_middle {
            out.extend(tagged(&side.mid_pre, source));
        }
        out.extend(tagged(&side.core, source));
        if !collapse_middle {
            out.extend(tagged(&side.mid_suf, source));
        }
        if !collapse_outer {
            out.extend(tagged(&side.outer_suf, source));
        }
    }
    if collapse_middle {
        out.extend(tagged(&s.mid_suf, 0));
    }
    if collapse_outer {
        out.extend(tagged(&s.outer_suf, 0));
    }
    out
}

pub fn format(cfg: &Config, value: &Value) -> String {
    format_to_parts(cfg, value).into_iter().map(|p| p.value).collect()
}

pub fn encode(parts: &[Part]) -> String {
    let mut out = String::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.push('\u{1e}');
        }
        out.push_str(p.kind);
        out.push('\u{1f}');
        out.push_str(&p.value);
        out.push('\u{1f}');
        out.push(char::from(b'0' + p.source));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(options: &str, input: &str) -> String {
        format(&Config::parse(options), &Value::parse(input))
    }

    #[test]
    fn rounds_to_fraction_digits() {
        assert_eq!(run("maxf=2;minf=0", "1.005"), "1.01");
        assert_eq!(run("maxf=3", "-0.0001"), "-0");
        assert_eq!(run("maxf=2;minf=2", "5"), "5.00");
    }

    #[test]
    fn groups_integers() {
        assert_eq!(run("maxf=3", "1234567.891"), "1,234,567.891");
        assert_eq!(run("grp=false", "1234567"), "1234567");
    }
}
