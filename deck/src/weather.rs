//! `OpenMeteo`: weather for the widget from Open-Meteo, fetched by spawning
//! `curl` (no HTTP crate). Port of `agent/weather.js`. Parsing and argument
//! building are pure functions; the spawn sits behind a replaceable `fn`.

use crate::services::WeatherSource;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

const TTL_MS: u64 = 15 * 60 * 1000;
/// After a failed fetch, do not try again for a minute: each try can cost 16 s.
const RETRY_MS: u64 = 60 * 1000;
const MAX_BODY: usize = 256 * 1024;
const MAX_CITY: usize = 80;
const MAX_CACHED: usize = 16;
const MAX_FILE: u64 = 256 * 1024;
const GEO_URL: &str = "https://geocoding-api.open-meteo.com/v1/search?count=1&language=en&format=json";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Geo {
    place: String,
    latitude: f64,
    longitude: f64,
}

impl Geo {
    fn valid(&self) -> bool {
        self.latitude.is_finite()
            && self.longitude.is_finite()
            && self.latitude.abs() <= 90.0
            && self.longitude.abs() <= 180.0
            && !self.place.is_empty()
            && self.place.chars().count() <= 120
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Cached {
    at: u64,
    data: Value,
}

#[derive(Default)]
struct State {
    loaded: bool,
    geo: HashMap<String, Geo>,
    results: HashMap<String, Cached>,
    /// Backoff after a failed fetch, only for the key that failed (a typo must not block the corrected city).
    retry: Option<(String, u64)>,
}

pub struct OpenMeteo {
    cache_dir: PathBuf,
    fetch: fn(&[String]) -> Option<String>,
    now: fn() -> u64,
    state: Mutex<State>,
    /// One fetch at a time; threads that waited find the result in the cache.
    fetching: Mutex<()>,
}

impl OpenMeteo {
    pub fn new(cache_dir: PathBuf) -> Self {
        Self::with(cache_dir, run_curl, system_ms)
    }

    fn with(cache_dir: PathBuf, fetch: fn(&[String]) -> Option<String>, now: fn() -> u64) -> Self {
        Self { cache_dir, fetch, now, state: Mutex::default(), fetching: Mutex::new(()) }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !st.loaded {
            st.loaded = true;
            st.geo = read_map::<Geo>(&self.cache_dir.join("geocode.json")).into_iter().filter(|(_, g)| g.valid()).collect();
            st.results = read_map::<Cached>(&self.cache_dir.join("weather.json")).into_iter().filter(|(_, c)| c.data.is_object()).collect();
        }
        st
    }

    fn lookup(&self, city: &str) -> Option<Geo> {
        let key = city.trim().to_lowercase();
        if let Some(g) = self.state().geo.get(&key) {
            return Some(g.clone());
        }
        let g = parse_geocode(&(self.fetch)(&geocode_args(city))?)?;
        let mut st = self.state();
        st.geo.insert(key, g.clone());
        save(&self.cache_dir.join("geocode.json"), &st.geo);
        Some(g)
    }

    fn fetch_weather(&self, city: &str, units: &str) -> Option<Value> {
        let geo = self.lookup(city)?;
        let body = (self.fetch)(&forecast_args(&geo, units == "F")?)?;
        parse_forecast(&body, &geo.place, units, &iso_time((self.now)()))
    }
}

impl WeatherSource for OpenMeteo {
    fn get(&self, city: &str, units: &str) -> Option<Value> {
        let city = valid_city(city)?;
        let units = if units == "F" { "F" } else { "C" };
        let key = format!("{}|{units}", city.to_lowercase());
        let hit = |st: &State| st.results.get(&key).cloned();
        let fresh = |h: &Option<Cached>| h.as_ref().filter(|c| (self.now)().saturating_sub(c.at) < TTL_MS).map(|c| c.data.clone());
        let stale = |h: Option<Cached>| {
            h.map(|mut c| {
                c.data["stale"] = Value::Bool(true);
                c.data
            })
        };

        let first = hit(&self.state());
        if let Some(d) = fresh(&first) {
            return Some(d);
        }
        let _one_fetch = self.fetching.lock().unwrap_or_else(|p| p.into_inner());
        let h = hit(&self.state());
        if let Some(d) = fresh(&h) {
            return Some(d);
        }
        if self.state().retry.as_ref().is_some_and(|(k, at)| *k == key && (self.now)() < *at) {
            return stale(h);
        }
        match self.fetch_weather(city, units) {
            Some(data) => {
                let mut st = self.state();
                st.results.insert(key, Cached { at: (self.now)(), data: data.clone() });
                if st.results.len() > MAX_CACHED {
                    let oldest = st.results.iter().min_by_key(|(_, c)| c.at).map(|(k, _)| k.clone());
                    if let Some(k) = oldest {
                        st.results.remove(&k);
                    }
                }
                save(&self.cache_dir.join("weather.json"), &st.results);
                Some(data)
            }
            None => {
                self.state().retry = Some((key, (self.now)() + RETRY_MS));
                stale(h)
            }
        }
    }
}

fn system_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn read_map<T: serde::de::DeserializeOwned>(file: &Path) -> HashMap<String, T> {
    if std::fs::metadata(file).map_or(true, |m| m.len() > MAX_FILE) {
        return HashMap::new();
    }
    std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Cache only: a failed write costs a refetch, nothing more.
fn save<T: Serialize>(file: &Path, map: &HashMap<String, T>) {
    if let (Some(dir), Ok(json)) = (file.parent(), serde_json::to_vec(map)) {
        let _ = std::fs::create_dir_all(dir);
        let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
        if std::fs::write(&tmp, json).is_ok() && std::fs::rename(&tmp, file).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// At most 80 chars, not blank, no control characters (they could break a log line or an argument).
fn valid_city(city: &str) -> Option<&str> {
    (!city.trim().is_empty() && city.chars().count() <= MAX_CITY && !city.chars().any(char::is_control)).then_some(city)
}

fn base_args() -> Vec<String> {
    ["--disable", "--silent", "--fail", "--max-time", "8", "--max-filesize", "262144", "--proto", "=https", "--proto-redir", "=https", "--get"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// The city is only ever the value of one `--data-urlencode name=` argument, so curl encodes it.
fn geocode_args(city: &str) -> Vec<String> {
    let mut a = base_args();
    a.extend(["--data-urlencode".into(), format!("name={}", city.trim()), GEO_URL.into()]);
    a
}

fn forecast_args(geo: &Geo, fahrenheit: bool) -> Option<Vec<String>> {
    if !geo.valid() {
        return None;
    }
    let unit = if fahrenheit { "&temperature_unit=fahrenheit" } else { "" };
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}&current=temperature_2m,weather_code,wind_speed_10m\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,sunrise,sunset&timezone=auto&forecast_days=4&wind_speed_unit=kmh{unit}",
        geo.latitude, geo.longitude
    );
    let mut a = base_args();
    a.push(url);
    Some(a)
}

fn parse_geocode(body: &str) -> Option<Geo> {
    let v: Value = serde_json::from_str(body).ok()?;
    let r = v.get("results")?.get(0)?;
    let g = Geo { place: r.get("name")?.as_str()?.to_string(), latitude: r.get("latitude")?.as_f64()?, longitude: r.get("longitude")?.as_f64()? };
    g.valid().then_some(g)
}

fn text(code: i64) -> &'static str {
    match code {
        0 => "Clear",
        1 => "Mostly clear",
        2 => "Partly cloudy",
        3 => "Cloudy",
        45 | 48 => "Fog",
        51..=57 => "Drizzle",
        61..=67 => "Rain",
        71..=77 => "Snow",
        80..=82 => "Showers",
        85 | 86 => "Snow showers",
        95..=99 => "Thunderstorm",
        _ => "Unknown",
    }
}

/// JavaScript's Math.round: halves go up, so -0.5 becomes 0.
fn round(x: &Value) -> Option<i64> {
    x.as_f64().filter(|f| f.is_finite() && f.abs() < 1e6).map(|f| (f + 0.5).floor() as i64)
}

fn parse_forecast(body: &str, place: &str, units: &str, fetched_at: &str) -> Option<Value> {
    let j: Value = serde_json::from_str(body).ok()?;
    let (c, d) = (j.get("current")?, j.get("daily")?);
    let day = |k: &str, i: usize| d.get(k)?.get(i);
    let code = |v: &Value| v.as_i64();
    let clock = |v: &Value| v.as_str().map(|s| s.chars().skip(11).take(5).collect::<String>());
    let cur_code = code(c.get("weather_code")?)?;
    let days: Option<Vec<Value>> = (1..=3)
        .map(|i| {
            let dc = code(day("weather_code", i)?)?;
            let date: String = day("time", i)?.as_str()?.chars().take(10).collect();
            Some(json!({ "date": date, "code": dc, "text": text(dc), "high": round(day("temperature_2m_max", i)?)?, "low": round(day("temperature_2m_min", i)?)? }))
        })
        .collect();
    Some(json!({
        "place": place,
        "tz": j.get("timezone")?.as_str()?,
        "units": units,
        "temp": round(c.get("temperature_2m")?)?,
        "code": cur_code,
        "text": text(cur_code),
        "high": round(day("temperature_2m_max", 0)?)?,
        "low": round(day("temperature_2m_min", 0)?)?,
        "sunrise": clock(day("sunrise", 0)?)?,
        "sunset": clock(day("sunset", 0)?)?,
        "windKmh": round(c.get("wind_speed_10m")?)?,
        "days": days?,
        "fetchedAt": fetched_at,
        "stale": false,
    }))
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ`, like JavaScript's toISOString.
fn iso_time(ms: u64) -> String {
    let (days, rem) = ((ms / 86_400_000) as i64, ms % 86_400_000);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z", rem / 3_600_000, rem / 60_000 % 60, rem / 1000 % 60, rem % 1000)
}

/// Where curl lives. On Windows only the one in System32, by absolute path, so nothing in PATH or the current folder can stand in for it.
fn curl_program(windows: bool, system_root: Option<&str>) -> PathBuf {
    if !windows {
        return PathBuf::from("curl");
    }
    let root = system_root.filter(|r| !r.is_empty()).unwrap_or("C:\\Windows");
    Path::new(root).join("System32").join("curl.exe")
}

fn run_curl(args: &[String]) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let mut cmd = Command::new(curl_program(cfg!(windows), std::env::var("SystemRoot").ok().as_deref()));
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let over = Arc::new(AtomicBool::new(false));
    let over2 = over.clone();
    // One byte over the cap tells an overflow from an exact fit.
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut out).take(MAX_BODY as u64 + 1).read_to_end(&mut buf);
        over2.store(buf.len() > MAX_BODY, Ordering::SeqCst);
        buf
    });
    // curl's own --max-time is 8 s; this is the backstop.
    let status = wait_child(Instant::now() + Duration::from_secs(12), &over, || child.try_wait());
    let status = match status {
        Some(s) => s,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return None;
        }
    };
    let body = reader.join().ok()?;
    (status.success() && body.len() <= MAX_BODY).then(|| String::from_utf8(body).ok()).flatten()
}

/// Polls until the child exits. An overflowing curl would block on a full pipe, so overflow ends the
/// wait (as does the deadline); a normal EOF does not, since curl may close stdout before it exits.
fn wait_child<S>(deadline: std::time::Instant, over: &AtomicBool, mut poll: impl FnMut() -> std::io::Result<Option<S>>) -> Option<S> {
    loop {
        match poll() {
            Ok(Some(s)) => return Some(s),
            Ok(None) if std::time::Instant::now() < deadline && !over.load(Ordering::SeqCst) => std::thread::sleep(std::time::Duration::from_millis(20)),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    const GEO: &str = r#"{"results":[{"name":"Cape Town","latitude":-33.9,"longitude":18.4,"country":"South Africa"}]}"#;
    const FORECAST: &str = r#"{"timezone":"Africa/Johannesburg",
      "current":{"temperature_2m":21.6,"weather_code":2,"wind_speed_10m":14.4},
      "daily":{"time":["2026-12-05","2026-12-06","2026-12-07","2026-12-08"],"weather_code":[2,0,61,95],
        "temperature_2m_max":[25.4,26.5,20.2,19.9],"temperature_2m_min":[15.1,16.4,14.5,13.6],
        "sunrise":["2026-12-05T05:32","","",""],"sunset":["2026-12-05T19:51","","",""]}}"#;

    // Each test runs on its own thread, so thread-locals give every test its own fake network.
    thread_local! {
        static CALLS: RefCell<Vec<Vec<String>>> = const { RefCell::new(Vec::new()) };
        static OFFLINE: Cell<bool> = const { Cell::new(false) };
        static NOW: Cell<u64> = const { Cell::new(0) };
    }
    const T0: u64 = 1_796_464_800_000; // 2026-12-05T10:00:00Z

    fn fake(args: &[String]) -> Option<String> {
        CALLS.with(|c| c.borrow_mut().push(args.to_vec()));
        if OFFLINE.with(Cell::get) {
            return None;
        }
        Some(if args.last()?.contains("geocoding") { GEO } else { FORECAST }.to_string())
    }
    fn now() -> u64 {
        NOW.with(Cell::get)
    }
    fn calls() -> Vec<Vec<String>> {
        CALLS.with(|c| c.borrow().clone())
    }

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Dir {
            static N: AtomicUsize = AtomicUsize::new(0);
            let p = std::env::temp_dir().join(format!("deck-weather-{}-{}", std::process::id(), N.fetch_add(1, SeqCst)));
            let _ = std::fs::remove_dir_all(&p);
            CALLS.with(|c| c.borrow_mut().clear());
            OFFLINE.with(|o| o.set(false));
            NOW.with(|n| n.set(T0));
            Dir(p)
        }
        fn make(&self) -> OpenMeteo {
            OpenMeteo::with(self.0.clone(), fake, now)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn happy_path_f_units_three_days() {
        let d = Dir::new();
        let w = d.make().get("Cape Town", "F").unwrap();
        assert_eq!(
            w,
            json!({
                "place": "Cape Town", "tz": "Africa/Johannesburg", "units": "F", "temp": 22, "code": 2, "text": "Partly cloudy",
                "high": 25, "low": 15, "sunrise": "05:32", "sunset": "19:51", "windKmh": 14,
                "days": [
                    { "date": "2026-12-06", "code": 0, "text": "Clear", "high": 27, "low": 16 },
                    { "date": "2026-12-07", "code": 61, "text": "Rain", "high": 20, "low": 15 },
                    { "date": "2026-12-08", "code": 95, "text": "Thunderstorm", "high": 20, "low": 14 },
                ],
                "fetchedAt": "2026-12-05T10:00:00.000Z", "stale": false,
            })
        );
        let c = calls();
        assert!(c[0].contains(&"name=Cape Town".to_string()));
        let url = c[1].last().unwrap();
        for p in ["temperature_unit=fahrenheit", "forecast_days=4", "timezone=auto", "wind_speed_unit=kmh", "latitude=-33.9", "longitude=18.4"] {
            assert!(url.contains(p), "{p}");
        }
        assert_eq!(Dir::new().make().get("Cape Town", "X").unwrap()["units"], "C");
    }

    #[test]
    fn celsius_omits_temperature_unit_and_geocode_is_cached_on_disk() {
        let d = Dir::new();
        d.make().get("Cape Town", "C").unwrap();
        assert!(!calls()[1].last().unwrap().contains("temperature_unit"));
        assert!(d.0.join("geocode.json").exists());
        CALLS.with(|c| c.borrow_mut().clear());
        NOW.with(|n| n.set(T0 + TTL_MS + 1));
        d.make().get("cape town", "C").unwrap(); // new instance: geocode from the file
        let c = calls();
        assert_eq!(c.len(), 1);
        assert!(c[0].last().unwrap().contains("api.open-meteo.com/v1/forecast"));
    }

    #[test]
    fn cache_hit_does_not_fetch_expiry_does_and_survives_restart() {
        let d = Dir::new();
        let w = d.make();
        w.get("Cape Town", "C").unwrap();
        let n = calls().len();
        w.get("Cape Town", "C").unwrap();
        assert_eq!(calls().len(), n);
        d.make().get("Cape Town", "C").unwrap(); // from weather.json
        assert_eq!(calls().len(), n);
        NOW.with(|t| t.set(T0 + TTL_MS + 1));
        w.get("Cape Town", "C").unwrap();
        assert_eq!(calls().len(), n + 1); // geocode is cached forever
    }

    #[test]
    fn failure_after_success_returns_stale_and_backs_off() {
        let d = Dir::new();
        let w = d.make();
        w.get("Cape Town", "C").unwrap();
        NOW.with(|t| t.set(T0 + TTL_MS + 1));
        OFFLINE.with(|o| o.set(true));
        let r = w.get("Cape Town", "C").unwrap();
        assert_eq!(r["stale"], true);
        assert_eq!(r["temp"], 22);
        let n = calls().len();
        w.get("Cape Town", "C").unwrap();
        assert_eq!(calls().len(), n, "no new fetch inside the retry window");
    }

    #[test]
    fn retry_window_only_blocks_the_city_that_failed() {
        let d = Dir::new();
        let w = d.make();
        OFFLINE.with(|o| o.set(true));
        assert!(w.get("Cpae Town", "C").is_none());
        OFFLINE.with(|o| o.set(false));
        let n = calls().len();
        assert!(w.get("Cpae Town", "C").is_none(), "same city stays in its retry window");
        assert_eq!(calls().len(), n);
        assert!(w.get("Cape Town", "C").is_some(), "the corrected city is fetched at once");
    }

    #[test]
    fn failure_with_no_cache_returns_none() {
        let d = Dir::new();
        OFFLINE.with(|o| o.set(true));
        assert!(d.make().get("Cape Town", "C").is_none());
    }

    #[test]
    fn bad_city_returns_none_without_fetching() {
        let d = Dir::new();
        let w = d.make();
        for city in ["", "   ", &"x".repeat(81), "Cape\nTown", "a\0b", "tab\there"] {
            assert!(w.get(city, "C").is_none(), "{city:?}");
        }
        assert!(calls().is_empty());
        assert!(valid_city(&"x".repeat(80)).is_some());
    }

    #[test]
    fn city_is_only_ever_one_data_urlencode_value() {
        for city in ["--output=evil", "-K x", "@file", "a=b&c=d", "Zürich", "x y"] {
            let a = geocode_args(city);
            let i = a.iter().position(|s| s == "--data-urlencode").unwrap();
            assert_eq!(a[i + 1], format!("name={city}"));
            assert_eq!(a.iter().filter(|s| s.contains(city)).count(), 1, "{city}");
            assert_eq!(a.last().unwrap(), GEO_URL);
        }
        let a = geocode_args(" Paris ");
        assert_eq!(a[a.iter().position(|s| s == "--data-urlencode").unwrap() + 1], "name=Paris");
        assert_eq!(a[0], "--disable");
        for bad in ["-L", "--location", "-k", "--insecure"] {
            assert!(!a.iter().any(|s| s == bad), "{bad}");
        }
        assert!(forecast_args(&Geo { place: "x".into(), latitude: 1.0, longitude: 1.0 }, true).unwrap()[0] == "--disable");
        for flag in ["--silent", "--fail", "--max-time", "--proto", "=https", "--get"] {
            assert!(a.iter().any(|s| s == flag), "{flag}");
        }
        assert!(forecast_args(&Geo { place: "x".into(), latitude: 91.0, longitude: 0.0 }, false).is_none());
    }

    #[test]
    fn parsers_reject_malformed_bodies() {
        for bad in ["", "null", "{}", r#"{"results":[]}"#, r#"{"results":[{"name":"x","latitude":"1","longitude":2}]}"#, r#"{"results":[{"name":"x","latitude":99,"longitude":2}]}"#] {
            assert!(parse_geocode(bad).is_none(), "{bad}");
        }
        assert_eq!(parse_geocode(GEO).unwrap().place, "Cape Town");
        for bad in ["", "[]", "{}", r#"{"timezone":"x","current":{},"daily":{}}"#, &FORECAST.replace("14.4", "\"hot\""), &FORECAST.replace("[2,0,61,95]", "[2,0,61]")] {
            assert!(parse_forecast(bad, "P", "C", "t").is_none(), "{bad}");
        }
        assert_eq!(round(&json!(-0.4)), Some(0));
        assert_eq!(round(&json!(-1.5)), Some(-1));
        assert_eq!(round(&json!(2.5)), Some(3));
    }

    #[test]
    fn curl_closing_stdout_before_it_exits_still_counts() {
        let far = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let (fine, over) = (AtomicBool::new(false), AtomicBool::new(true));
        let mut polls = 0;
        assert_eq!(wait_child(far, &fine, || { polls += 1; Ok((polls == 3).then_some(0)) }), Some(0));
        assert_eq!(wait_child(far, &over, || Ok(None::<i32>)), None, "overflow stops the wait");
        assert_eq!(wait_child(std::time::Instant::now(), &fine, || Ok(None::<i32>)), None, "so does the deadline");
    }

    #[test]
    fn iso_time_matches_javascript() {
        assert_eq!(iso_time(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_time(T0), "2026-12-05T10:00:00.000Z");
        assert_eq!(iso_time(951_825_600_123), "2000-02-29T12:00:00.123Z");
    }

    #[test]
    fn curl_path_is_absolute_in_system32_on_windows() {
        assert_eq!(curl_program(true, Some("D:\\Win")), Path::new("D:\\Win").join("System32").join("curl.exe"));
        assert_eq!(curl_program(true, None), Path::new("C:\\Windows").join("System32").join("curl.exe"));
        assert_eq!(curl_program(true, Some("")), Path::new("C:\\Windows").join("System32").join("curl.exe"));
        assert_eq!(curl_program(false, Some("D:\\Win")), PathBuf::from("curl"));
    }
}
