//! `Temporal`: the namespace, its constructors, and the records their objects stand for.
//!
//! Records live in a side table of the heap, keyed by object id. The namespace is empty until a
//! script that names `Temporal` runs (`Heap::note_source`) or reads a property of it.
use crate::fast_hash::HashMap;
use crate::runtime::heap::property_map::attr;
use crate::runtime::{Heap, JsStr, Value};

use super::{BuiltinContext, BuiltinError, BUILTINS};

pub(crate) mod arith;
pub(crate) mod calendar;
pub(crate) mod coerce;
pub(crate) mod cx;
mod duration;
mod format;
mod instant;
pub(crate) mod iso;
pub(crate) mod locale;
mod options;
mod parse;
mod plain_date;
mod plain_date_time;
mod plain_month_day;
mod plain_time;
mod plain_year_month;
mod round;
mod now;
pub(crate) mod tzif;
pub(crate) mod zone;
mod zoned;
mod zoned_date_time;

use arith::{Duration, Time};
use calendar::Calendar;
use iso::Date;

pub const DURATION: usize = 0;
pub const INSTANT: usize = 1;
pub const PLAIN_TIME: usize = 2;
pub const PLAIN_DATE: usize = 3;
pub const PLAIN_DATE_TIME: usize = 4;
pub const PLAIN_YEAR_MONTH: usize = 5;
pub const PLAIN_MONTH_DAY: usize = 6;
pub const ZONED_DATE_TIME: usize = 7;
pub const NOW: usize = 8;
const TYPES: usize = 9;

const NAMES: [&str; TYPES] = ["Duration", "Instant", "PlainTime", "PlainDate", "PlainDateTime", "PlainYearMonth", "PlainMonthDay", "ZonedDateTime", "Now"];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Record {
    Duration(Duration),
    Instant(i128),
    Time(Time),
    Date(Date, Calendar),
    DateTime(Date, Time, Calendar),
    YearMonth(Date, Calendar),
    MonthDay(Date, Calendar),
    Zoned(i128, zone::TimeZone, Calendar),
}

#[derive(Default, Debug)]
pub struct State {
    records: HashMap<usize, Record>,
    protos: [Option<usize>; TYPES],
    pub namespace: Option<usize>,
    pub helpers: Option<usize>,
    pub pending: bool,
}

impl State {
    pub fn roots(&self) -> impl Iterator<Item = usize> + '_ {
        self.protos.iter().flatten().copied().chain(self.namespace).chain(self.helpers)
    }

    /// The function `realm/intl.js` leaves for `toLocaleString`.
    pub fn hook(&self, heap: &Heap) -> Option<Value> {
        match heap.get_prop(self.helpers?, "format") {
            Value::Undefined => None,
            found => Some(found),
        }
    }

    pub fn sweep(&mut self, live: impl Fn(&usize) -> bool) {
        self.records.retain(|id, _| live(id));
    }
}

pub type Func = fn(&[Value], &mut BuiltinContext) -> Result<Value, BuiltinError>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Constructor,
    Static,
    Method,
    Getter,
}

pub struct Def {
    pub ty: usize,
    pub kind: Kind,
    pub name: &'static str,
    pub display: &'static str,
    pub length: u8,
    pub run: Func,
}

macro_rules! entry {
    (sync $f:path) => {{
        fn run(args: &[$crate::runtime::Value], ctx: &mut $crate::runtime::builtins::BuiltinContext) -> Result<$crate::runtime::Value, $crate::runtime::builtins::BuiltinError> {
            $f(args, ctx.heap).map_err(|thrown| $crate::runtime::builtins::temporal::cx::thrown(thrown, ctx.heap))
        }
        run as $crate::runtime::builtins::temporal::Func
    }};
    (task $f:path) => {{
        fn run(args: &[$crate::runtime::Value], ctx: &mut $crate::runtime::builtins::BuiltinContext) -> Result<$crate::runtime::Value, $crate::runtime::builtins::BuiltinError> {
            $crate::runtime::builtins::temporal::cx::drive(args, ctx, |cx, args| Box::pin($f(cx, args)))
        }
        run as $crate::runtime::builtins::temporal::Func
    }};
    (new $f:path) => {{
        fn run(args: &[$crate::runtime::Value], ctx: &mut $crate::runtime::builtins::BuiltinContext) -> Result<$crate::runtime::Value, $crate::runtime::builtins::BuiltinError> {
            if !ctx.heap.constructing_builtin {
                return Err($crate::runtime::builtins::temporal::cx::thrown($crate::runtime::builtins::temporal::cx::Throw::Type("constructor requires new".into()), ctx.heap));
            }
            $crate::runtime::builtins::temporal::cx::drive(args, ctx, |cx, args| Box::pin($f(cx, args)))
        }
        run as $crate::runtime::builtins::temporal::Func
    }};
}
pub(crate) use entry;

macro_rules! def {
    (ctor $ty:expr, $length:expr, $kind:ident $f:path) => {
        $crate::runtime::builtins::temporal::Def { ty: $ty, kind: $crate::runtime::builtins::temporal::Kind::Constructor, name: "", display: "", length: $length, run: $crate::runtime::builtins::temporal::entry!($kind $f) }
    };
    (static $ty:expr, $name:literal, $length:expr, $kind:ident $f:path) => {
        $crate::runtime::builtins::temporal::Def { ty: $ty, kind: $crate::runtime::builtins::temporal::Kind::Static, name: $name, display: $name, length: $length, run: $crate::runtime::builtins::temporal::entry!($kind $f) }
    };
    (method $ty:expr, $name:literal, $length:expr, $kind:ident $f:path) => {
        $crate::runtime::builtins::temporal::Def { ty: $ty, kind: $crate::runtime::builtins::temporal::Kind::Method, name: $name, display: $name, length: $length, run: $crate::runtime::builtins::temporal::entry!($kind $f) }
    };
    (get $ty:expr, $name:literal, $kind:ident $f:path) => {
        $crate::runtime::builtins::temporal::Def { ty: $ty, kind: $crate::runtime::builtins::temporal::Kind::Getter, name: $name, display: concat!("get ", $name), length: 0, run: $crate::runtime::builtins::temporal::entry!($kind $f) }
    };
}
pub(crate) use def;

fn tables() -> [&'static [Def]; TYPES] {
    [duration::DEFS, instant::DEFS, plain_time::DEFS, plain_date::DEFS, plain_date_time::DEFS, plain_year_month::DEFS, plain_month_day::DEFS, zoned_date_time::DEFS, now::DEFS]
}

fn offsets() -> [usize; TYPES + 1] {
    let mut offsets = [0; TYPES + 1];
    for (index, table) in tables().iter().enumerate() {
        offsets[index + 1] = offsets[index] + table.len();
    }
    offsets
}

pub fn owns(id: u16) -> bool {
    usize::from(id) >= BUILTINS.len()
}

fn definition(id: u16) -> Option<&'static Def> {
    let mut at = usize::from(id).checked_sub(BUILTINS.len())?;
    for table in tables() {
        if at < table.len() {
            return Some(&table[at]);
        }
        at -= table.len();
    }
    None
}

pub fn name(id: u16) -> &'static str {
    match definition(id) {
        Some(def) if def.kind == Kind::Constructor => NAMES[def.ty],
        Some(def) => def.display,
        None => "?",
    }
}

pub fn length(id: u16) -> i32 {
    definition(id).map_or(0, |def| i32::from(def.length))
}

pub fn dispatch(id: u16, args: &[Value], ctx: &mut BuiltinContext) -> Result<Value, BuiltinError> {
    match definition(id) {
        Some(def) => (def.run)(args, ctx),
        None => Err(BuiltinError::Throw(Value::String(JsStr::from("invalid builtin id")))),
    }
}

pub fn record(heap: &Heap, value: &Value) -> Option<Record> {
    match value {
        Value::Object(id) => heap.temporal.records.get(id).copied(),
        _ => None,
    }
}

pub fn create(heap: &mut Heap, ty: usize, record: Record) -> Value {
    let prototype = heap.temporal.protos[ty];
    let id = heap.alloc_object_with_prototype(prototype);
    heap.temporal.records.insert(id, record);
    Value::Object(id)
}

/// Gives the object a constructor was called on its record.
pub fn initialize(heap: &mut Heap, this: &Value, record: Record) -> Value {
    if let Value::Object(id) = this {
        heap.temporal.records.insert(*id, record);
    }
    this.clone()
}

fn static_text(text: &str) -> Value {
    Value::String(JsStr::from(text))
}

/// Fills the namespace the global `Temporal` names.
pub fn realize(heap: &mut Heap) {
    if !std::mem::take(&mut heap.temporal.pending) {
        return;
    }
    let Some(namespace) = heap.temporal.namespace else { return };
    let function_prototype = match heap.intrinsic("Function") {
        Value::Object(function) => heap.get_prop(function, "prototype").as_object_id(),
        _ => None,
    };
    heap.forget_host_names(namespace);
    heap.define_own_data(namespace, "Symbol.toStringTag", static_text("Temporal"), attr::CONFIGURABLE);
    let base = BUILTINS.len();
    let offsets = offsets();
    for (ty, table) in tables().iter().enumerate() {
        if table.is_empty() {
            continue;
        }
        if ty == NOW {
            let now = heap.alloc_object();
            for (index, def) in table.iter().enumerate() {
                heap.define_own_data(now, def.name, Value::Builtin((base + offsets[ty] + index) as u16), attr::HIDDEN);
            }
            heap.define_own_data(now, "Symbol.toStringTag", static_text("Temporal.Now"), attr::CONFIGURABLE);
            heap.define_own_data(namespace, NAMES[ty], Value::Object(now), attr::HIDDEN);
            continue;
        }
        let constructor = heap.alloc_object_with_prototype(function_prototype);
        let prototype = heap.alloc_object();
        heap.temporal.protos[ty] = Some(prototype);
        for (index, def) in table.iter().enumerate() {
            let id = (base + offsets[ty] + index) as u16;
            let (target, key) = match def.kind {
                Kind::Constructor => {
                    heap.set_prop(constructor, "__call__", Value::Builtin(id));
                    heap.define_own_data(constructor, "length", Value::Int(i32::from(def.length)), attr::CONFIGURABLE);
                    heap.define_own_data(constructor, "name", static_text(NAMES[ty]), attr::CONFIGURABLE);
                    continue;
                }
                Kind::Static => (constructor, def.name),
                Kind::Method | Kind::Getter => (prototype, def.name),
            };
            if def.kind == Kind::Getter {
                heap.define_js_accessor(target, key, Some(Value::Builtin(id)), None);
                heap.set_own_property_attrs(target, key, attr::CONFIGURABLE);
            } else {
                heap.define_own_data(target, key, Value::Builtin(id), attr::HIDDEN);
            }
        }
        heap.define_own_data(constructor, "prototype", Value::Object(prototype), 0);
        heap.define_own_data(prototype, "constructor", Value::Object(constructor), attr::HIDDEN);
        heap.define_own_data(prototype, "Symbol.toStringTag", static_text(&format!("Temporal.{}", NAMES[ty])), attr::CONFIGURABLE);
        heap.define_own_data(namespace, NAMES[ty], Value::Object(constructor), attr::HIDDEN);
    }
}

/// The record behind `this`, of the type `ty`.
pub fn this_record(heap: &Heap, args: &[Value], ty: usize) -> cx::R<Record> {
    let expected = |record: &Record| match (record, ty) {
        (Record::Duration(_), DURATION) | (Record::Instant(_), INSTANT) | (Record::Time(_), PLAIN_TIME) | (Record::Date(..), PLAIN_DATE) | (Record::DateTime(..), PLAIN_DATE_TIME) | (Record::YearMonth(..), PLAIN_YEAR_MONTH) | (Record::MonthDay(..), PLAIN_MONTH_DAY) | (Record::Zoned(..), ZONED_DATE_TIME) => true,
        _ => false,
    };
    match args.first().and_then(|this| record(heap, this)) {
        Some(found) if expected(&found) => Ok(found),
        _ => cx::type_error("receiver is not the expected Temporal type"),
    }
}

#[cfg(test)]
mod tests {
    use crate::host::HostHooks;
    use crate::realm::Realm;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Capture(Rc<RefCell<Vec<String>>>);

    impl HostHooks for Capture {
        fn print(&self, args: &[&str]) {
            self.0.borrow_mut().push(args.join(" "));
        }
    }

    fn run(source: &str) -> Vec<String> {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let host = Capture(lines.clone());
        let mut realm = Realm::new();
        realm.run_script(&host, source).expect("script runs");
        lines.take()
    }

    #[test]
    fn plain_date_arithmetic() {
        let lines = run("print(String(Temporal.PlainDate.from('2021-03-04').add({ months: 11 })), Temporal.PlainDate.from('2020-01-31').until('2021-03-01', { largestUnit: 'year' }).toString());");
        assert_eq!(lines, ["2022-02-04 P1Y1M1D"]);
    }

    #[test]
    fn global_is_replaced_on_first_read() {
        let lines = run("var before = Object.getOwnPropertyDescriptor(globalThis, 'Temporal'); print(typeof Temporal.Duration, before.writable, before.enumerable, before.configurable);");
        assert_eq!(lines, ["function true false true"]);
    }

    #[test]
    fn subclasses_get_their_prototype() {
        let lines = run("class Day extends Temporal.PlainDate {} var day = new Day(2000, 5, 2); print(day instanceof Day, day.toString(), Object.prototype.toString.call(day));");
        assert_eq!(lines, ["true 2000-05-02 [object Temporal.PlainDate]"]);
    }

    #[test]
    fn options_are_read_in_spec_order() {
        let lines = run(
            "var log = []; var options = { get largestUnit() { log.push('largestUnit'); return 'hour'; }, get roundingIncrement() { log.push('increment'); return 1; }, get roundingMode() { log.push('mode'); return 'trunc'; }, get smallestUnit() { log.push('smallestUnit'); return 'day'; } }; try { new Temporal.PlainDate(2025, 8, 14).since(new Temporal.PlainDate(2025, 3, 14), options); } catch (e) { log.push(e.name); } print(log.join());",
        );
        assert_eq!(lines, ["largestUnit,increment,mode,smallestUnit,RangeError"]);
    }

    #[test]
    fn calendar_fields_of_known_dates() {
        let lines = run(
            "function show(iso, cal) { var d = Temporal.PlainDate.from(iso).withCalendar(cal); print(cal, d.era, d.eraYear, d.year, d.monthCode, d.day, d.monthsInYear, d.daysInYear); } show('2000-01-01', 'hebrew'); show('2023-03-22', 'chinese'); show('2000-03-20', 'persian'); show('2000-01-01', 'islamic-civil'); show('2024-05-01', 'japanese'); show('1989-01-07', 'japanese'); show('2000-01-01', 'ethioaa'); show('2000-01-01', 'roc');",
        );
        assert_eq!(
            lines,
            [
                "hebrew am 5760 5760 M04 23 13 385",
                "chinese undefined undefined 2023 M02L 1 13 384",
                "persian ap 1379 1379 M01 1 12 366",
                "islamic-civil ah 1420 1420 M09 24 12 355",
                "japanese reiwa 6 2024 M05 1 12 366",
                "japanese showa 64 1989 M01 7 12 365",
                "ethioaa aa 7492 7492 M04 22 13 365",
                "roc roc 89 89 M01 1 12 366",
            ]
        );
    }

    #[test]
    fn calendar_arithmetic_counts_calendar_units() {
        let lines = run(
            "var a = Temporal.PlainDate.from({ calendar: 'hebrew', year: 5784, monthCode: 'M05L', day: 1 }); var b = a.add({ years: 1 }); print(b.monthCode, b.year); print(a.until(b, { largestUnit: 'month' }).toString()); var c = Temporal.PlainDate.from({ calendar: 'chinese', year: 2023, monthCode: 'M02L', day: 1 }); print(c.add({ years: 1 }).monthCode, c.add({ months: 1 }).monthCode);",
        );
        assert_eq!(lines, ["M06 5785", "P13M", "M02 M03"]);
    }

    #[test]
    fn extreme_calendar_years_are_range_errors() {
        let lines = run("for (var c of ['chinese', 'dangi', 'hebrew', 'islamic-umalqura', 'persian']) { try { Temporal.PlainDate.from({ calendar: c, year: 999999, month: 1, day: 1 }); print('no'); } catch (e) { print(e.name); } }");
        assert_eq!(lines, ["RangeError"; 5]);
    }

    #[test]
    fn datetime_format_takes_temporal_values() {
        let lines = run(
            "var f = new Intl.DateTimeFormat('en', { timeZone: 'UTC' }); print(f.format(new Temporal.PlainDate(2024, 12, 26))); print(new Temporal.PlainTime(11, 46, 40).toLocaleString('en')); try { f.format(new Temporal.PlainYearMonth(2024, 12)); } catch (e) { print(e.name); } try { new Temporal.PlainDate(2024, 12, 26, 'hebrew').toLocaleString('en'); } catch (e) { print(e.name); } try { f.formatRange(new Temporal.PlainDate(2024, 1, 1), new Temporal.PlainTime(1, 1)); } catch (e) { print(e.name); }",
        );
        assert_eq!(lines, ["12/26/2024", "11:46:40 AM", "RangeError", "RangeError", "TypeError"]);
    }

    #[test]
    fn brand_checks() {
        let lines = run("try { Temporal.PlainDate.prototype.year; } catch (e) { print(e.name); } try { Temporal.PlainDate(2000, 1, 1); } catch (e) { print(e.name); }");
        assert_eq!(lines, ["TypeError", "TypeError"]);
    }
}
