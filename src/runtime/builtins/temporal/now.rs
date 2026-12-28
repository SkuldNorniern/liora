//! `Temporal.Now`.
use std::time::{SystemTime, UNIX_EPOCH};

use super::calendar::Calendar;
use super::cx::{Cx, R};
use super::instant::create_instant;
use super::plain_date::{arg, create_date};
use super::plain_date_time::create_date_time;
use super::plain_time::create_time;
use super::zone::{self, TimeZone};
use super::zoned;
use super::zoned_date_time::create_zoned;
use super::{Def, NOW, def};
use crate::runtime::{Heap, JsStr, Value};

pub static DEFS: &[Def] = &[
    def!(static NOW, "timeZoneId", 0, sync time_zone_id),
    def!(static NOW, "instant", 0, sync instant),
    def!(static NOW, "plainDateTimeISO", 0, task plain_date_time_iso),
    def!(static NOW, "zonedDateTimeISO", 0, task zoned_date_time_iso),
    def!(static NOW, "plainDateISO", 0, task plain_date_iso),
    def!(static NOW, "plainTimeISO", 0, task plain_time_iso),
];

fn system_zone() -> TimeZone {
    zone::parse_identifier(&crate::runtime::zone::local_name()).unwrap_or(TimeZone::UTC)
}

fn epoch_ns() -> i128 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(since) => since.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    }
}

fn time_zone_id(_: &[Value], _: &mut Heap) -> R<Value> {
    Ok(Value::String(JsStr::from(system_zone().id())))
}

fn instant(_: &[Value], heap: &mut Heap) -> R<Value> {
    create_instant(heap, epoch_ns())
}

fn zone_argument(heap: &Heap, args: &[Value]) -> R<TimeZone> {
    match arg(args, 1) {
        Value::Undefined => Ok(system_zone()),
        value => zone::to_time_zone_identifier(heap, &value),
    }
}

async fn plain_date_time_iso(cx: Cx, args: Vec<Value>) -> R<Value> {
    let zone = zone_argument(cx.heap(), &args)?;
    let (date, time) = zoned::date_time_for(&zone, epoch_ns());
    create_date_time(cx.heap(), date, time, Calendar::Iso8601)
}

async fn zoned_date_time_iso(cx: Cx, args: Vec<Value>) -> R<Value> {
    let zone = zone_argument(cx.heap(), &args)?;
    create_zoned(cx.heap(), epoch_ns(), zone, Calendar::Iso8601)
}

async fn plain_date_iso(cx: Cx, args: Vec<Value>) -> R<Value> {
    let zone = zone_argument(cx.heap(), &args)?;
    let (date, _) = zoned::date_time_for(&zone, epoch_ns());
    create_date(cx.heap(), date, Calendar::Iso8601)
}

async fn plain_time_iso(cx: Cx, args: Vec<Value>) -> R<Value> {
    let zone = zone_argument(cx.heap(), &args)?;
    let (_, time) = zoned::date_time_for(&zone, epoch_ns());
    Ok(create_time(cx.heap(), time))
}
