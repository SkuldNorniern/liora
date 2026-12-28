//! The local time zone. UTC until the embedder asks for the system's.

use std::sync::atomic::{AtomicBool, Ordering};

static SYSTEM: AtomicBool = AtomicBool::new(false);

/// Makes dates local to the system's time zone from now on.
pub fn use_system() {
    SYSTEM.store(true, Ordering::Relaxed);
}

/// The IANA name of the local time zone.
pub fn local_name() -> String {
    if SYSTEM.load(Ordering::Relaxed) { system::name().unwrap_or_else(|| "UTC".into()) } else { "UTC".into() }
}

/// Milliseconds local time is ahead of UTC at `t`.
pub fn local_offset_ms(t: f64) -> f64 {
    if !SYSTEM.load(Ordering::Relaxed) || !t.is_finite() {
        return 0.0;
    }
    thread_local! {
        static LAST: std::cell::Cell<(i64, f64)> = const { std::cell::Cell::new((i64::MIN, 0.0)) };
    }
    // Offsets only change on a quarter hour.
    let quarter = (t / 900_000.0).floor() as i64;
    LAST.with(|last| {
        let (known, offset) = last.get();
        if known == quarter {
            return offset;
        }
        let offset = system::offset_ms(None, quarter as f64 * 900_000.0).unwrap_or(0.0);
        last.set((quarter, offset));
        offset
    })
}

/// Milliseconds the named zone is ahead of UTC at `t`; `None` for a name the system does not know.
pub fn offset_ms(name: &str, t: f64) -> Option<f64> {
    if name.eq_ignore_ascii_case("UTC") { Some(0.0) } else { system::offset_ms(Some(name), t) }
}

/// A zone's name as the time zone database spells it, and the name it links to when it is an old one.
#[cfg(windows)]
pub fn spelling(name: &str) -> Option<(&'static str, Option<&'static str>)> {
    const OLD: [(&str, &str); 3] = [("Asia/Calcutta", "Asia/Kolkata"), ("Europe/Kiev", "Europe/Kyiv"), ("America/Buenos_Aires", "America/Argentina/Buenos_Aires")];
    let known = system::NAMES.iter().find(|(_, iana)| iana.eq_ignore_ascii_case(name))?.1;
    Some((known, OLD.iter().find(|(old, _)| *old == known).map(|(_, new)| *new)))
}

#[cfg(windows)]
mod system {
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        weekday: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millis: u16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct DynamicZone {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTime,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTime,
        daylight_bias: i32,
        key: [u16; 128],
        no_daylight: u8,
    }

    impl DynamicZone {
        fn empty() -> Self {
            Self {
                bias: 0,
                standard_name: [0; 32],
                standard_date: SystemTime::default(),
                standard_bias: 0,
                daylight_name: [0; 32],
                daylight_date: SystemTime::default(),
                daylight_bias: 0,
                key: [0; 128],
                no_daylight: 0,
            }
        }

        fn key(&self) -> String {
            let end = self.key.iter().position(|&c| c == 0).unwrap_or(self.key.len());
            String::from_utf16_lossy(&self.key[..end])
        }
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDynamicTimeZoneInformation(zone: *mut DynamicZone) -> u32;
        fn SystemTimeToTzSpecificLocalTimeEx(zone: *const DynamicZone, utc: *const SystemTime, local: *mut SystemTime) -> i32;
        fn FileTimeToSystemTime(file: *const u64, system: *mut SystemTime) -> i32;
        fn SystemTimeToFileTime(system: *const SystemTime, file: *mut u64) -> i32;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn EnumDynamicTimeZoneInformation(index: u32, zone: *mut DynamicZone) -> u32;
    }

    /// Windows names of common zones; the first IANA name of a Windows zone is the one reported.
    pub const NAMES: &[(&str, &str)] = &[
        ("Korea Standard Time", "Asia/Seoul"),
        ("Tokyo Standard Time", "Asia/Tokyo"),
        ("China Standard Time", "Asia/Shanghai"),
        ("China Standard Time", "Asia/Hong_Kong"),
        ("Taipei Standard Time", "Asia/Taipei"),
        ("Singapore Standard Time", "Asia/Singapore"),
        ("Singapore Standard Time", "Asia/Manila"),
        ("Singapore Standard Time", "Asia/Kuala_Lumpur"),
        ("SE Asia Standard Time", "Asia/Bangkok"),
        ("SE Asia Standard Time", "Asia/Jakarta"),
        ("SE Asia Standard Time", "Asia/Ho_Chi_Minh"),
        ("India Standard Time", "Asia/Kolkata"),
        ("India Standard Time", "Asia/Calcutta"),
        ("Pakistan Standard Time", "Asia/Karachi"),
        ("Bangladesh Standard Time", "Asia/Dhaka"),
        ("Nepal Standard Time", "Asia/Kathmandu"),
        ("Arabian Standard Time", "Asia/Dubai"),
        ("Iran Standard Time", "Asia/Tehran"),
        ("Israel Standard Time", "Asia/Jerusalem"),
        ("Arab Standard Time", "Asia/Riyadh"),
        ("Vladivostok Standard Time", "Asia/Vladivostok"),
        ("Russian Standard Time", "Europe/Moscow"),
        ("Turkey Standard Time", "Europe/Istanbul"),
        ("GMT Standard Time", "Europe/London"),
        ("GMT Standard Time", "Europe/Dublin"),
        ("GMT Standard Time", "Europe/Lisbon"),
        ("W. Europe Standard Time", "Europe/Berlin"),
        ("W. Europe Standard Time", "Europe/Amsterdam"),
        ("W. Europe Standard Time", "Europe/Rome"),
        ("W. Europe Standard Time", "Europe/Stockholm"),
        ("W. Europe Standard Time", "Europe/Vienna"),
        ("W. Europe Standard Time", "Europe/Zurich"),
        ("Romance Standard Time", "Europe/Paris"),
        ("Romance Standard Time", "Europe/Madrid"),
        ("Romance Standard Time", "Europe/Brussels"),
        ("Romance Standard Time", "Europe/Copenhagen"),
        ("Central Europe Standard Time", "Europe/Budapest"),
        ("Central Europe Standard Time", "Europe/Prague"),
        ("Central European Standard Time", "Europe/Warsaw"),
        ("GTB Standard Time", "Europe/Bucharest"),
        ("GTB Standard Time", "Europe/Athens"),
        ("FLE Standard Time", "Europe/Kiev"),
        ("FLE Standard Time", "Europe/Kyiv"),
        ("FLE Standard Time", "Europe/Helsinki"),
        ("Egypt Standard Time", "Africa/Cairo"),
        ("South Africa Standard Time", "Africa/Johannesburg"),
        ("W. Central Africa Standard Time", "Africa/Lagos"),
        ("E. Africa Standard Time", "Africa/Nairobi"),
        ("Eastern Standard Time", "America/New_York"),
        ("Eastern Standard Time", "America/Toronto"),
        ("Central Standard Time", "America/Chicago"),
        ("Mountain Standard Time", "America/Denver"),
        ("US Mountain Standard Time", "America/Phoenix"),
        ("Pacific Standard Time", "America/Los_Angeles"),
        ("Pacific Standard Time", "America/Vancouver"),
        ("Alaskan Standard Time", "America/Anchorage"),
        ("Hawaiian Standard Time", "Pacific/Honolulu"),
        ("Atlantic Standard Time", "America/Halifax"),
        ("Newfoundland Standard Time", "America/St_Johns"),
        ("Central Standard Time (Mexico)", "America/Mexico_City"),
        ("SA Pacific Standard Time", "America/Bogota"),
        ("SA Pacific Standard Time", "America/Lima"),
        ("Pacific SA Standard Time", "America/Santiago"),
        ("E. South America Standard Time", "America/Sao_Paulo"),
        ("Argentina Standard Time", "America/Buenos_Aires"),
        ("Argentina Standard Time", "America/Argentina/Buenos_Aires"),
        ("AUS Eastern Standard Time", "Australia/Sydney"),
        ("AUS Eastern Standard Time", "Australia/Melbourne"),
        ("E. Australia Standard Time", "Australia/Brisbane"),
        ("Cen. Australia Standard Time", "Australia/Adelaide"),
        ("W. Australia Standard Time", "Australia/Perth"),
        ("New Zealand Standard Time", "Pacific/Auckland"),
        ("UTC", "UTC"),
        ("UTC", "Etc/UTC"),
    ];

    fn local() -> DynamicZone {
        let mut zone = DynamicZone::empty();
        // SAFETY: the pointer is to a structure of the layout the call fills.
        unsafe { GetDynamicTimeZoneInformation(&mut zone) };
        zone
    }

    fn named(name: &str) -> Option<DynamicZone> {
        thread_local! {
            static KNOWN: std::cell::RefCell<crate::fast_hash::HashMap<String, Option<DynamicZone>>> = Default::default();
        }
        if let Some(found) = KNOWN.with(|known| known.borrow().get(name).copied()) {
            return found;
        }
        let key = NAMES.iter().find(|(_, iana)| iana.eq_ignore_ascii_case(name)).map(|(key, _)| *key);
        let found = key.and_then(|key| {
            (0..).find_map(|index| {
                let mut zone = DynamicZone::empty();
                // SAFETY: as in `local`; the call returns nonzero past the last zone.
                let status = unsafe { EnumDynamicTimeZoneInformation(index, &mut zone) };
                if status != 0 {
                    return Some(None);
                }
                (zone.key() == key).then_some(Some(zone))
            })?
        });
        KNOWN.with(|known| known.borrow_mut().insert(name.to_string(), found));
        found
    }

    pub fn name() -> Option<String> {
        let key = local().key();
        NAMES.iter().find(|(windows, _)| *windows == key).map(|(_, iana)| iana.to_string())
    }

    pub fn offset_ms(name: Option<&str>, t: f64) -> Option<f64> {
        let zone = match name {
            Some(name) => named(name)?,
            None => local(),
        };
        /// 1601-01-01 to 1970-01-01.
        const EPOCH_MS: f64 = 11_644_473_600_000.0;
        // The calls know the years 1601 to 30827.
        let shifted = (t + EPOCH_MS).clamp(864e5, 9e14);
        let file = (shifted * 10_000.0) as u64;
        let (mut utc, mut local, mut local_file) = (SystemTime::default(), SystemTime::default(), 0u64);
        // SAFETY: every pointer is to a live local of the type the call takes.
        let ok = unsafe {
            FileTimeToSystemTime(&file, &mut utc) != 0
                && SystemTimeToTzSpecificLocalTimeEx(&zone, &utc, &mut local) != 0
                && SystemTimeToFileTime(&local, &mut local_file) != 0
        };
        ok.then(|| ((local_file as i64 - file as i64) as f64 / 600_000_000.0).round() * 60_000.0)
    }
}

#[cfg(unix)]
mod system {
    #[repr(C)]
    struct Tm {
        fields: [i32; 9],
        offset: std::ffi::c_long,
        zone: *const std::ffi::c_char,
    }

    unsafe extern "C" {
        fn localtime_r(time: *const i64, out: *mut Tm) -> *mut Tm;
    }

    pub fn name() -> Option<String> {
        if let Some(name) = std::env::var("TZ").ok().filter(|name| name.contains('/')) {
            return Some(name.trim_start_matches(':').to_string());
        }
        let link = std::fs::read_link("/etc/localtime").ok()?;
        link.to_str()?.split_once("zoneinfo/").map(|(_, name)| name.to_string())
    }

    pub fn offset_ms(zone: Option<&str>, t: f64) -> Option<f64> {
        if zone.is_some_and(|zone| Some(zone) != name().as_deref()) {
            return None;
        }
        let seconds = (t / 1000.0) as i64;
        let mut out = Tm { fields: [0; 9], offset: 0, zone: std::ptr::null() };
        // SAFETY: both pointers are to live locals; the structure has the libc layout.
        let done = unsafe { localtime_r(&seconds, &mut out) };
        (!done.is_null()).then(|| out.offset as f64 * 1000.0)
    }
}

#[cfg(not(any(windows, unix)))]
mod system {
    pub fn name() -> Option<String> {
        None
    }

    pub fn offset_ms(_name: Option<&str>, _t: f64) -> Option<f64> {
        None
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn named_zones_know_their_offsets() {
        let hours = |name: &str, t: f64| super::offset_ms(name, t).map(|ms| ms / 3_600_000.0);
        // 2024-01-15 and 2024-07-15, noon UTC.
        let (winter, summer) = (1_705_320_000_000.0, 1_721_044_800_000.0);
        assert_eq!(hours("Asia/Seoul", winter), Some(9.0));
        assert_eq!((hours("America/New_York", winter), hours("America/New_York", summer)), (Some(-5.0), Some(-4.0)));
        assert_eq!((hours("Europe/Paris", winter), hours("Europe/Paris", summer)), (Some(1.0), Some(2.0)));
        assert_eq!(hours("Nowhere/Town", winter), None);
    }
}
