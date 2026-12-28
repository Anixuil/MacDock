//! Manual city only. Geocoding and forecasts use fixed HTTPS endpoints.
//! No location sensor, implicit city, account, or background search on install.
use super::super::api::{wake, Action, Activity, Context, Effect, InputKind, Page, Row};
use crate::{
    i18n::{lang, t, Lang},
    island::tools::Day,
};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};

const PERMISSION: u32 = 201;
const CITY: u32 = 202;
const CLEAR: u32 = 203;
const ALERTS: u32 = 204;
const REFRESH: u32 = 205;
const DAILY: u32 = 206;
const SHOW: u32 = 207;
const CHOICE: u32 = 220;
const SERVICE: &str = "Weather service unavailable. Try again later.";
const EMPTY: &str = "No matching city. Add the region or country.";
const BAD_DATA: &str = "Weather data is incomplete";
const RETRY: Duration = Duration::from_secs(300);
const FRESH: Duration = Duration::from_secs(1800);
const CHOSEN: &str = "calendar_city";

#[derive(Clone, Debug, PartialEq)]
struct City {
    name: String,
    lat: f64,
    lon: f64,
}

impl City {
    fn parse(data: &Value) -> Option<Self> {
        let name = data["name"].as_str()?.trim();
        let lat = data["latitude"].as_f64()?;
        let lon = data["longitude"].as_f64()?;
        if name.is_empty()
            || name.len() > 400
            || name.chars().any(char::is_control)
            || !(-90.0..=90.).contains(&lat)
            || !(-180.0..=180.).contains(&lon)
        {
            return None;
        }
        Some(Self {
            name: name.into(),
            lat,
            lon,
        })
    }
    fn value(&self) -> Value {
        json!({"name":self.name,"latitude":self.lat,"longitude":self.lon})
    }
}

fn names(geo: &Value) -> Vec<City> {
    let mut cities = Vec::new();
    for row in geo["results"].as_array().into_iter().flatten().take(6) {
        if let Some(mut city) = City::parse(row) {
            for field in ["admin1", "country"] {
                if let Some(region) = row[field]
                    .as_str()
                    .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control) && s.len() < 100)
                {
                    if !city.name.split(" · ").any(|s| s == region) {
                        city.name.push_str(" · ");
                        city.name.push_str(region);
                    }
                }
            }
            if !cities.contains(&city) {
                cities.push(city);
            }
        }
    }
    cities
}

fn encode(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(b) {
            out.push(*b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[derive(Clone, Debug)]
struct DayForecast {
    day: Day,
    low: Option<f64>,
    high: Option<f64>,
    code: Option<u32>,
    probability: Option<u32>,
    rain: Option<f64>,
}
#[derive(Clone, Debug)]
struct Rain {
    time: String,
    odds: u32,
}
#[derive(Clone, Debug)]
struct Forecast {
    place: String,
    checked: String,
    zone: String,
    temperature: f64,
    feels: Option<f64>,
    humidity: Option<u32>,
    wind: Option<f64>,
    code: Option<u32>,
    precip: Option<f64>,
    daily: Vec<DayForecast>,
    rain: Option<Rain>,
}

fn percent(v: &Value) -> Option<u32> {
    v.as_u64().filter(|&n| n <= 100).map(|n| n as u32)
}
fn measurement(v: Option<f64>, unit: &str) -> String {
    v.map(|x| format!("{x:.1}{unit}")).unwrap_or_else(|| "—".into())
}

fn describe(code: Option<u32>) -> &'static str {
    match code {
        Some(0) => t("Clear sky"),
        Some(
            c @ (1..=3
            | 45
            | 48
            | 51
            | 53
            | 55..=57
            | 61
            | 63
            | 65..=67
            | 71..=77
            | 80..=82
            | 85
            | 86
            | 95..=99),
        ) => t(crate::widget_data::describe(c).0),
        _ => "—",
    }
}

fn minute(stamp: &str) -> Option<i64> {
    let date = Day::parse(stamp.get(..10)?)?;
    if stamp.get(10..11)? != "T" || stamp.get(13..14)? != ":" {
        return None;
    }
    let h = stamp.get(11..13)?.parse::<i64>().ok()?;
    let m = stamp.get(14..16)?.parse::<i64>().ok()?;
    if !(0..24).contains(&h) || !(0..60).contains(&m) {
        return None;
    }
    Some(super::dates::serial(date) as i64 * 1440 + h * 60 + m)
}

fn rain_soon(hourly: &Value, current: &str) -> Option<Rain> {
    let local = minute(current)?;
    for (idx, stamp) in hourly["time"].as_array()?.iter().take(390).enumerate() {
        let Some(time) = stamp.as_str() else { continue };
        let Some(at) = minute(time) else { continue };
        if at <= local {
            continue;
        }
        if at > local + 12 * 60 {
            break;
        }
        let Some(odds) = percent(&hourly["precipitation_probability"][idx]) else {
            continue;
        };
        if odds >= 50
            && (hourly["rain"][idx].as_f64().unwrap_or_default() > 0.
                || hourly["showers"][idx].as_f64().unwrap_or_default() > 0.
                || matches!(
                    hourly["weather_code"][idx].as_u64(),
                    Some(51..=67 | 80..=82 | 95..=99)
                ))
        {
            return Some(Rain {
                time: time.to_owned(),
                odds,
            });
        }
    }
    None
}

fn parse(city: &City, raw: &Value) -> Option<Forecast> {
    let current = &raw["current"];
    let daily = &raw["daily"];
    let time = current["time"].as_str()?;
    minute(time)?;
    let mut days = Vec::new();
    for (i, stamp) in daily["time"].as_array()?.iter().take(15).enumerate() {
        let Some(date) = stamp.as_str().and_then(Day::parse) else {
            continue;
        };
        days.push(DayForecast {
            day: date,
            low: daily["temperature_2m_min"][i].as_f64(),
            high: daily["temperature_2m_max"][i].as_f64(),
            code: daily["weather_code"][i]
                .as_u64()
                .and_then(|k| u32::try_from(k).ok()),
            probability: percent(&daily["precipitation_probability_max"][i]),
            rain: daily["precipitation_sum"][i].as_f64(),
        });
    }
    if days.is_empty() {
        return None;
    }
    Some(Forecast {
        place: city.name.clone(),
        checked: time.replace('T', " "),
        zone: raw["timezone"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(64)
            .collect(),
        temperature: current["temperature_2m"].as_f64()?,
        feels: current["apparent_temperature"].as_f64(),
        humidity: percent(&current["relative_humidity_2m"]),
        wind: current["wind_speed_10m"].as_f64(),
        code: current["weather_code"]
            .as_u64()
            .and_then(|k| u32::try_from(k).ok()),
        precip: current["precipitation"].as_f64(),
        rain: rain_soon(&raw["hourly"], time),
        daily: days,
    })
}

fn request(host: &str, path: &str) -> Result<Value, &'static str> {
    let (status, body) =
        crate::claude_oauth::get(host, path, "Accept: application/json\r\n").map_err(|_| SERVICE)?;
    if status != 200 {
        return Err(SERVICE);
    }
    serde_json::from_str(&body).map_err(|_| BAD_DATA)
}

enum Response {
    Select(Vec<City>),
    Data(Forecast),
}

fn query(input: &Value, language: &str, stop: &AtomicBool) -> Result<Response, &'static str> {
    if stop.load(Ordering::Acquire) {
        return Err(SERVICE);
    }
    let city = if let Some(name) = input.as_str() {
        if !valid_name(name) {
            return Err(EMPTY);
        }
        let path = format!(
            "/v1/search?name={}&count=6&language={language}&format=json",
            encode(name.trim())
        );
        let mut found = names(&request("geocoding-api.open-meteo.com", &path)?);
        match found.len() {
            0 => return Err(EMPTY),
            1 => found.remove(0),
            _ => return Ok(Response::Select(found)),
        }
    } else {
        City::parse(input).ok_or(EMPTY)?
    };
    if stop.load(Ordering::Acquire) {
        return Err(SERVICE);
    }
    let path=format!(concat!("/v1/forecast?latitude={:.3}&longitude={:.3}&timezone=auto&forecast_days=15",
        "&current=temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,precipitation,wind_speed_10m",
        "&hourly=precipitation_probability,weather_code,rain,showers",
        "&daily=temperature_2m_max,temperature_2m_min,weather_code,precipitation_probability_max,precipitation_sum"),
        city.lat,city.lon);
    let raw = request("api.open-meteo.com", &path)?;
    parse(&city, &raw).map(Response::Data).ok_or(BAD_DATA)
}

fn valid_name(name: &str) -> bool {
    let name = name.trim();
    (2..=100).contains(&name.chars().count()) && !name.chars().any(char::is_control)
}
fn valid_input(city: &Value) -> bool {
    city.as_str().is_some_and(valid_name) || City::parse(city).is_some()
}

#[derive(Default)]
pub(super) struct Weather {
    city: Value,
    forecast: Option<Forecast>,
    options: Vec<City>,
    request: Option<(Receiver<Result<Response, &'static str>>, Arc<AtomicBool>)>,
    last: Option<Instant>,
    error: Option<&'static str>,
    daily: bool,
    alerted: Option<String>,
}

impl Weather {
    pub fn clear(&mut self) {
        if let Some((_, flag)) = self.request.take() {
            flag.store(true, Ordering::Release);
        }
        *self = Self::default();
    }

    fn load(&mut self, ctx: &Context) {
        if self.request.is_some() || !ctx.on("weather") || !valid_input(&self.city) {
            return;
        }
        let key = self.city.clone();
        let language = match lang() {
            Lang::ZhCn => "zh",
            Lang::Id => "id",
            Lang::En => "en",
        };
        let host = ctx.host;
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        self.last = Some(Instant::now());
        let result = std::thread::Builder::new()
            .name("island-forecast".into())
            .spawn(move || {
                let answer = query(&key, language, &cancel);
                if !cancel.load(Ordering::Acquire) && tx.send(answer).is_ok() {
                    wake(host);
                }
            });
        if result.is_err() {
            self.error = Some(SERVICE);
        } else {
            self.request = Some((rx, stop));
        }
    }

    pub fn poll(&mut self, ctx: &Context) -> Vec<Effect> {
        let mut out = Vec::new();
        if !ctx.on("weather") {
            if self.request.is_some() || !self.city.is_null() {
                self.clear();
            }
            return out;
        }
        let raw = &ctx.settings[CHOSEN];
        if self.city != *raw {
            self.clear();
            if valid_input(raw) {
                self.city = raw.clone();
            }
        }
        if self.city.is_null() {
            return out;
        }
        if let Some((rx, _)) = &self.request {
            let result = match rx.try_recv() {
                Ok(v) => v,
                Err(TryRecvError::Empty) => return out,
                Err(TryRecvError::Disconnected) => Err(SERVICE),
            };
            self.request = None;
            self.error = None;
            match result {
                Ok(Response::Select(options)) => self.options = options,
                Ok(Response::Data(data)) => self.forecast = Some(data),
                Err(e) => self.error = Some(e),
            }
            if ctx.page == Some(Page::Weather) {
                out.push(Effect::Refresh);
            }
        }
        let alerts = ctx.on("calendar_weather_alert");
        let period = if self.error.is_some() { RETRY } else { FRESH };
        let wanted = ctx.page == Some(Page::Weather) || alerts || ctx.on("calendar_weather_strip");
        if wanted && self.options.is_empty() && self.last.is_none_or(|v| v.elapsed() >= period) {
            self.load(ctx);
        }
        if alerts && !ctx.quiet && self.request.is_none() && self.error.is_none() {
            if let Some(data) = &self.forecast {
                if let Some(rain) = &data.rain {
                    if self.alerted.as_ref() != Some(&rain.time) {
                        out.push(Effect::Toast(format!(
                            "{} · {} {} · {}%",
                            data.place,
                            t("Rain expected"),
                            rain.time.replace('T', " "),
                            rain.odds
                        )));
                        self.alerted = Some(rain.time.clone());
                    }
                } else {
                    self.alerted = None;
                }
            }
        }
        out
    }

    pub fn activity(&self, ctx: &Context) -> Option<Activity> {
        if !ctx.on("weather") || !ctx.on("calendar_weather_strip") || self.error.is_some() {
            return None;
        }
        let data = self.forecast.as_ref()?;
        Some(Activity::new(
            Page::Weather,
            8,
            format!("{}  {:.0}°C", data.place, data.temperature),
            1,
        ))
    }

    pub fn rows(&self, ctx: &Context, rows: &mut Vec<Row>) {
        rows.push(Row::heading(t("Weather")));
        if !ctx.on("weather") {
            rows.push(Row::item(
                PERMISSION,
                t("Enable online weather"),
                t("Only a city you enter is sent to Open-Meteo."),
            ));
            return;
        }
        let city = &ctx.settings[CHOSEN];
        let name = city
            .as_str()
            .or_else(|| city["name"].as_str())
            .unwrap_or_default();
        rows.push(Row::item(
            CITY,
            t("City"),
            if name.is_empty() {
                t("Enter a city or region")
            } else {
                name
            },
        ));
        if !name.is_empty() {
            rows.push(Row::buttons([(REFRESH, t("Refresh")), (CLEAR, t("Remove city"))]));
            rows.push(Row::toggle(
                SHOW,
                t("Show weather on the island"),
                ctx.on("calendar_weather_strip"),
            ));
            rows.push(Row::toggle(
                ALERTS,
                t("Rain alerts for the next 12 hours"),
                ctx.on("calendar_weather_alert"),
            ));
        }
        if self.city != *city {
            return;
        }
        if self.request.is_some() {
            rows.push(Row::text(t("Updating forecast…")));
        }
        if let Some(error) = self.error {
            rows.push(Row::text(t(error)));
            if self.forecast.is_some() {
                rows.push(Row::text(t("Showing the last successful forecast")));
            }
        }
        if !self.options.is_empty() {
            rows.push(Row::heading(t("Choose the matching city")));
            for (index, choice) in self.options.iter().enumerate() {
                rows.push(Row::item(
                    CHOICE + index as u32,
                    &choice.name,
                    format!("{:.2}°, {:.2}°", choice.lat, choice.lon),
                ));
            }
        }
        if let Some(data) = &self.forecast {
            rows.push(Row::heading(format!(
                "{}   {:.1} °C · {}",
                data.place,
                data.temperature,
                describe(data.code)
            )));
            rows.push(Row::text(format!("{}   {}", data.checked, data.zone)));
            rows.push(Row::text(format!(
                "{} {} · {} {} · {} {}",
                t("Feels like"),
                measurement(data.feels, " °C"),
                t("Humidity"),
                data.humidity.map_or_else(|| "—".into(), |n| format!("{n}%")),
                t("Wind"),
                measurement(data.wind, " km/h")
            )));
            rows.push(Row::text(format!(
                "{} {}",
                t("Precipitation"),
                measurement(data.precip, " mm")
            )));
            if let Some(r) = &data.rain {
                rows.push(Row::text(format!(
                    "{} {} · {}%",
                    t("Rain expected"),
                    r.time.replace('T', " "),
                    r.odds
                )));
            }
            rows.push(Row::item(
                DAILY,
                t("15-day forecast"),
                t(if self.daily { "Collapse" } else { "Expand" }),
            ));
            if self.daily {
                for day in &data.daily {
                    let chance = day.probability.map_or_else(|| "—".into(), |n| format!("{n}%"));
                    rows.push(Row::text(format!(
                        "{:02}-{:02}    {}    {} / {}    {}   {}",
                        day.day.1,
                        day.day.2,
                        describe(day.code),
                        measurement(day.low, "°"),
                        measurement(day.high, "°"),
                        chance,
                        measurement(day.rain, " mm")
                    )));
                }
            }
        }
        rows.push(Row::text("Open-Meteo · GeoNames"));
    }

    pub fn act(&mut self, ctx: &Context, action: Action) -> Vec<Effect> {
        if matches!(action, Action::Click(PERMISSION)) {
            return vec![Effect::Open(Page::Permissions)];
        }
        if !ctx.on("weather") {
            return vec![];
        }
        match action {
            Action::Click(CITY) => {
                let c = &ctx.settings[CHOSEN];
                let name = c
                    .as_str()
                    .or_else(|| c["name"].as_str())
                    .unwrap_or_default()
                    .split(" · ")
                    .next()
                    .unwrap_or_default();
                vec![Effect::Edit(
                    CITY,
                    t("Enter a city or region").into(),
                    name.into(),
                    InputKind::Line,
                )]
            }
            Action::Edited(CITY, value) => {
                let name = value.trim();
                if !valid_name(name) {
                    return vec![Effect::Toast(t("Enter 2 to 100 characters for the city").into())];
                }
                self.clear();
                vec![Effect::Set(CHOSEN.into(), json!(name))]
            }
            Action::Click(CLEAR) => {
                self.clear();
                vec![Effect::Set(CHOSEN.into(), Value::Null)]
            }
            Action::Click(REFRESH) => {
                if self.last.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)) {
                    self.options.clear();
                    self.load(ctx);
                }
                vec![Effect::Refresh]
            }
            Action::Click(ALERTS) => super::toggle(ctx, "calendar_weather_alert"),
            Action::Click(SHOW) => super::toggle(ctx, "calendar_weather_strip"),
            Action::Click(DAILY) => {
                self.daily = !self.daily;
                vec![Effect::Refresh]
            }
            Action::Click(id) if id >= CHOICE => self
                .options
                .get((id - CHOICE) as usize)
                .map(|v| vec![Effect::Set(CHOSEN.into(), v.value())])
                .unwrap_or_default(),
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn city_is_manual_and_query_components_are_encoded() {
        assert_eq!(encode("北 京&x"), "%E5%8C%97%20%E4%BA%AC%26x");
        assert!(!valid_input(&json!(" ")));
        assert!(!valid_input(&json!({"name":"Bad","latitude":99,"longitude":0})));
        let geo = json!({"results":[{"name":"北京","admin1":"北京","country":"中国","latitude":39.9,"longitude":116.4}]});
        let cities = names(&geo);
        assert_eq!(cities[0].name, "北京 · 中国");
        assert_eq!(City::parse(&cities[0].value()).as_ref(), Some(&cities[0]));
    }

    #[test]
    fn nightly_rain_uses_city_time_and_rejects_past_snow_and_far_forecast() {
        let hours = json!({"time":["2026-12-31T23:00","2027-01-01T00:00","2027-01-01T01:00","2027-01-01T14:00"],
            "precipitation_probability":[90,85,57,99],"weather_code":[61,71,61,61]});
        let rain = rain_soon(&hours, "2026-12-31T23:30").unwrap();
        assert_eq!((rain.time.as_str(), rain.odds), ("2027-01-01T01:00", 57));
        assert!(rain_soon(&hours, "2027-01-01T01:01").is_none());
    }

    #[test]
    fn fifteen_day_forecast_does_not_turn_missing_values_into_zero() {
        let days = (1..=16).map(|d| format!("2027-01-{d:02}")).collect::<Vec<_>>();
        let city = City {
            name: "Sample".into(),
            lat: 0.,
            lon: 0.,
        };
        let forecast = parse(
            &city,
            &json!({"current":{"time":"2027-01-01T01:20","temperature_2m":3.0},
            "daily":{"time":days,"temperature_2m_max":[9,null]}}),
        )
        .unwrap();
        assert_eq!(forecast.daily.len(), 15);
        assert_eq!(forecast.daily[0].high, Some(9.));
        assert_eq!(forecast.daily[1].high, None);
        assert_eq!(forecast.humidity, None);
    }
}
