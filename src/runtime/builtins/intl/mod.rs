//! `Intl`: the services the self-hosted script in `realm/intl.js` asks of the engine.
use crate::runtime::{Heap, JsStr, Value};

mod data;
mod casing;
mod collate;
mod datefmt;
mod decimal;
mod duration;
mod likely;
mod list;
mod numfmt;
mod locale;
mod names;
mod plural;
mod segment;
mod tag;

fn strings(args: &[Value]) -> Vec<Option<String>> {
    let args = if let [Value::Object(_), rest @ ..] = args { rest } else { args };
    args.iter()
        .map(|value| match value {
            Value::String(s) => Some(s.to_string()),
            _ => None,
        })
        .collect()
}

fn text(value: Option<String>) -> Value {
    value.map_or(Value::Undefined, |v| Value::String(JsStr::from(v)))
}

pub fn canon(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    text(a.first().cloned().flatten().and_then(|t| locale::canonical(&t)))
}

pub fn make(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let get = |i: usize| a.get(i).and_then(|v| v.as_deref());
    let Some(tag) = get(0) else { return Value::Undefined };
    let keywords = std::array::from_fn(|i| (locale::KEYS[i], get(5 + i)));
    let with = locale::Overrides { language: get(1), script: get(2), region: get(3), variants: get(4), keywords };
    text(locale::construct(tag, &with))
}

pub fn part(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    match (a.first().cloned().flatten(), a.get(1).cloned().flatten()) {
        (Some(tag), Some(name)) => text(locale::part(&tag, &name)),
        _ => Value::Undefined,
    }
}

pub fn maximize(args: &[Value], _heap: &mut Heap) -> Value {
    text(strings(args).first().cloned().flatten().and_then(|t| locale::maximize(&t)))
}

pub fn minimize(args: &[Value], _heap: &mut Heap) -> Value {
    text(strings(args).first().cloned().flatten().and_then(|t| locale::minimize(&t)))
}

pub fn info(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    match (a.first().cloned().flatten(), a.get(1).cloned().flatten()) {
        (Some(tag), Some(what)) => text(locale::info(&tag, &what)),
        _ => Value::Undefined,
    }
}

pub fn values(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    text(a.first().cloned().flatten().and_then(|key| tag::LOCALE.section("values").get(&key).map(String::from)))
}

thread_local! {
    static LAST: std::cell::RefCell<Option<(String, std::rc::Rc<numfmt::Config>)>> = const { std::cell::RefCell::new(None) };
}

fn config(text: &str) -> std::rc::Rc<numfmt::Config> {
    LAST.with(|last| {
        let mut last = last.borrow_mut();
        if let Some((key, cfg)) = last.as_ref() {
            if key == text {
                return cfg.clone();
            }
        }
        let cfg = std::rc::Rc::new(numfmt::Config::parse(text));
        *last = Some((text.to_string(), cfg.clone()));
        cfg
    })
}

fn parsed(a: &[Option<String>], at: usize) -> decimal::Value {
    decimal::Value::parse(a.get(at).and_then(|v| v.as_deref()).unwrap_or("NaN"))
}

pub fn number_parts(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let cfg = config(a.first().and_then(|v| v.as_deref()).unwrap_or(""));
    text(Some(numfmt::encode(&numfmt::format_to_parts(&cfg, &parsed(&a, 1)))))
}

pub fn number_text(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let cfg = config(a.first().and_then(|v| v.as_deref()).unwrap_or(""));
    text(Some(numfmt::format(&cfg, &parsed(&a, 1))))
}

pub fn number_range(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let cfg = config(a.first().and_then(|v| v.as_deref()).unwrap_or(""));
    text(Some(numfmt::encode(&numfmt::range_parts(&cfg, &parsed(&a, 1), &parsed(&a, 2)))))
}

pub fn plural_select(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let cfg = config(a.first().and_then(|v| v.as_deref()).unwrap_or(""));
    let ordinal = a.get(2).and_then(|v| v.as_deref()) == Some("ordinal");
    text(Some(numfmt::select(&cfg, &parsed(&a, 1), ordinal).to_string()))
}

pub fn plural_categories(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let language = a.first().and_then(|v| v.as_deref()).unwrap_or("en");
    let ordinal = a.get(1).and_then(|v| v.as_deref()) == Some("ordinal");
    text(Some(plural::categories(language, ordinal).join(",")))
}

pub fn available(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    text(a.first().cloned().flatten().filter(|t| locale::available(t)).map(|_| "1".to_string()))
}

pub fn currency_digits(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let code = a.first().cloned().flatten().unwrap_or_default();
    text(Some(plural::NUMBERS.section("curdigits").get(&code).unwrap_or("2").to_string()))
}

pub fn numbering_system(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let name = a.first().cloned().flatten().unwrap_or_default();
    text(plural::NUMBERS.section("nudigits").get(&name).map(str::to_string))
}

pub fn default_numbering_system(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let tag = a.first().cloned().flatten().unwrap_or_default();
    text(Some(numfmt::get("nsym", &tag, "nu").unwrap_or("latn").to_string()))
}

pub fn list_format(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let get = |i: usize| a.get(i).and_then(|v| v.as_deref()).unwrap_or("");
    let items: Vec<String> = a.iter().skip(3).map(|v| v.clone().unwrap_or_default()).collect();
    let mut parts = list::list_parts(get(0), get(1), get(2), &items);
    for part in parts.iter_mut().filter(|p| p.kind == "element") {
        part.value.clear();
    }
    text(Some(numfmt::encode(&parts)))
}

pub fn relative_format(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let get = |i: usize| a.get(i).and_then(|v| v.as_deref()).unwrap_or("");
    let cfg = config(get(0));
    text(Some(numfmt::encode(&list::relative_parts(&cfg, get(1), get(2), get(3), get(4)))))
}

pub fn duration_format(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let get = |i: usize| a.get(i).and_then(|v| v.as_deref()).unwrap_or("");
    let request = duration::Request::parse(get(0), get(1));
    text(Some(numfmt::encode(&duration::format_parts(&request))))
}

pub fn date_format(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let get = |i: usize| a.get(i).and_then(|v| v.as_deref()).unwrap_or("");
    let ms: i128 = get(1).parse().unwrap_or(0);
    let offset: i64 = get(2).parse().unwrap_or(0);
    text(Some(numfmt::encode(&datefmt::format(get(0), ms, offset))))
}

pub fn date_text(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let get = |i: usize| a.get(i).and_then(|v| v.as_deref()).unwrap_or("");
    let ms: i128 = get(1).parse().unwrap_or(0);
    let offset: i64 = get(2).parse().unwrap_or(0);
    text(Some(datefmt::format(get(0), ms, offset).iter().map(|p| p.value.as_str()).collect()))
}

pub fn date_pattern(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let config = datefmt::Config::parse(a.first().and_then(|v| v.as_deref()).unwrap_or(""));
    text(Some(datefmt::pattern(&config)))
}

pub fn date_range(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let get = |i: usize| a.get(i).and_then(|v| v.as_deref()).unwrap_or("");
    let number = |i: usize| get(i).parse::<i128>().unwrap_or(0);
    text(Some(numfmt::encode(&datefmt::range(get(0), number(1), number(2) as i64, number(3), number(4) as i64))))
}

pub fn date_data(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let get = |i: usize| a.get(i).and_then(|v| v.as_deref()).unwrap_or("");
    text(datefmt::get(get(0), get(1), get(2)).map(str::to_string))
}

pub fn collate(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let get = |i: usize| a.get(i).and_then(|v| v.as_deref()).unwrap_or("");
    Value::Int(collate::compare(get(0), get(1), get(2)))
}

pub fn segment(args: &[Value], _heap: &mut Heap) -> Value {
    let args = if let [Value::Object(_), rest @ ..] = args { rest } else { args };
    let (Some(Value::String(granularity)), Some(Value::String(input))) = (args.first(), args.get(1)) else { return Value::Undefined };
    let units: Vec<u16> = (0..input.units()).filter_map(|i| input.unit_at(i)).collect();
    let marks = segment::boundaries(&granularity.to_string(), &units);
    let mut out = String::new();
    for (i, (start, word)) in marks.iter().enumerate() {
        let end = marks.get(i + 1).map_or(units.len(), |m| m.0);
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!("{start}:{end}:{}", u8::from(*word)));
    }
    text(Some(out))
}

pub fn display_name(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let get = |i: usize| a.get(i).and_then(|v| v.as_deref()).unwrap_or("");
    text(names::display(get(0), get(1), get(2), get(3), get(4) != "standard"))
}

pub fn locale_case(args: &[Value], _heap: &mut Heap) -> Value {
    let a = strings(args);
    let get = |i: usize| a.get(i).and_then(|v| v.as_deref()).unwrap_or("");
    text(casing::convert(get(0), get(1), get(2) == "upper"))
}
