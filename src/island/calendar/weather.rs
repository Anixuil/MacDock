//! The user chooses a city or opts into Windows location. Automatic coordinates
//! live only in the forecast worker and are never saved to the city preference.
use super::super::api::{wake, Action, Activity, Context, Effect, InputKind, Page, Row, WeatherCard, WeatherNow};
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
const CURRENT: u32 = 208;
const FORECAST_SETTINGS: u32 = 209;
const CHOICE: u32 = 220;
const SERVICE: &str = "Weather service unavailable. Try again later.";
const EMPTY: &str = "No matching city. Add the region or country.";
const BAD_DATA: &str = "Weather data is incomplete";
const NO_LOCATION: &str = "Enable Windows location or enter a city.";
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
    day: Day,
    temperature: f64,
    is_day: bool,
    feels: Option<f64>,
    humidity: Option<u32>,
    wind: Option<f64>,
    code: Option<u32>,
    precip: Option<f64>,
    daily: Vec<DayForecast>,
    rain: Option<Rain>,
}

impl Forecast {
    /// 顶栏和实况卡共用天气代码、昼夜、天气描述和缓存状态。
    fn now(&self, stale: bool) -> WeatherNow {
        WeatherNow {
            temperature: self.temperature,
            code: self.code,
            is_day: self.is_day,
            condition: describe(self.code).into(),
            stale,
        }
    }

    /// 只取实况当地日期对应的高低温，避免将其他日期或缺失的数值当成今日预报。
    fn card(&self, stale: bool) -> WeatherCard {
        let today = self.daily.iter().find(|d| d.day == self.day)
            .filter(|d| !matches!((d.low, d.high), (Some(low), Some(high)) if low > high));
        WeatherCard {
            now: self.now(stale),
            place: self.place.clone(),
            checked: self.checked.clone(),
            feels: measurement(self.feels, " °C"),
            humidity: self.humidity.map_or_else(|| "—".into(), |n| format!("{n}%")),
            wind: measurement(self.wind, " km/h"),
            precipitation: measurement(self.precip, " mm"),
            high: today.and_then(|day| day.high),
            low: today.and_then(|day| day.low),
        }
    }
}

fn percent(v: &Value) -> Option<u32> {
    v.as_u64().filter(|&n| n <= 100).map(|n| n as u32)
}
fn measurement(v: Option<f64>, unit: &str) -> String {
    v.map(|x| format!("{x:.1}{unit}")).unwrap_or_else(|| "—".into())
}

pub(in crate::island) fn describe(code: Option<u32>) -> &'static str {
    match code {
        Some(0) => t("Clear sky"),
        Some(63) => t("Moderate rain"),
        Some(71) => t("Light snow"),
        Some(73) => t("Moderate snow"),
        Some(75) => t("Heavy snow"),
        Some(
            c @ (1..=3
            | 45
            | 48
            | 51
            | 53
            | 55..=57
            | 61
            | 65..=67
            | 77
            | 80..=82
            | 85
            | 86
            | 95..=99),
        ) => t(crate::widget_data::describe(c).0),
        _ => "—",
    }
}

fn local_time(stamp: &str) -> Option<(Day, i64)> {
    let date = Day::parse(stamp.get(..10)?)?;
    if stamp.get(10..11)? != "T" || stamp.get(13..14)? != ":" {
        return None;
    }
    let h = stamp.get(11..13)?.parse::<i64>().ok()?;
    let m = stamp.get(14..16)?.parse::<i64>().ok()?;
    if !(0..24).contains(&h) || !(0..60).contains(&m) {
        return None;
    }
    Some((date, h * 60 + m))
}

fn minute(stamp: &str) -> Option<i64> {
    let (date, minutes) = local_time(stamp)?;
    Some(super::dates::serial(date) as i64 * 1440 + minutes)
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
    let (day, local_minute) = local_time(time)?;
    // 昼夜以预报地点为准。旧响应缺少昼夜标志时，按当地时间估计，避免误用电脑时区。
    let is_day = match current["is_day"].as_u64() {
        Some(0) => false,
        Some(1) => true,
        _ => (6 * 60..18 * 60).contains(&local_minute),
    };
    let mut days = Vec::new();
    // 单日预报缺失不影响已经取得的实况。
    for (i, stamp) in daily["time"].as_array().into_iter().flatten().take(15).enumerate() {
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
    Some(Forecast {
        place: city.name.clone(),
        checked: time.get(..16)?.replace('T', " "),
        zone: raw["timezone"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(64)
            .collect(),
        day,
        temperature: current["temperature_2m"].as_f64()?,
        is_day,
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

/// 顶栏、实况页和详细预报共用一次请求，昼夜和温度取自同一组当地实况。
fn forecast_path(city: &City) -> String {
    format!(
        concat!(
            "/v1/forecast?latitude={:.3}&longitude={:.3}&timezone=auto&forecast_days=15",
            "&current=temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,is_day,precipitation,wind_speed_10m",
            "&hourly=precipitation_probability,weather_code,rain,showers",
            "&daily=temperature_2m_max,temperature_2m_min,weather_code,precipitation_probability_max,precipitation_sum"
        ),
        city.lat, city.lon
    )
}

fn query(input: &Value, language: &str, stop: &AtomicBool) -> Result<Response, &'static str> {
    if stop.load(Ordering::Acquire) {
        return Err(SERVICE);
    }
    let city = if use_current(input) {
        let (lat, lon) = crate::weather_location::current().ok_or(NO_LOCATION)?;
        City {
            name: t("Current location").into(),
            lat,
            lon,
        }
    } else if let Some(name) = input.as_str() {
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
    let raw = request("api.open-meteo.com", &forecast_path(&city))?;
    parse(&city, &raw).map(Response::Data).ok_or(BAD_DATA)
}

fn valid_name(name: &str) -> bool {
    let name = name.trim();
    (2..=100).contains(&name.chars().count()) && !name.chars().any(char::is_control)
}
fn use_current(city: &Value) -> bool {
    city["current"] == true
}
fn valid_input(city: &Value) -> bool {
    use_current(city) || city.as_str().is_some_and(valid_name) || City::parse(city).is_some()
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
        let weather_open = matches!(ctx.page, Some(Page::CurrentWeather | Page::Weather));
        if let Some((rx, _)) = &self.request {
            let result = match rx.try_recv() {
                Ok(v) => v,
                Err(TryRecvError::Empty) => return out,
                Err(TryRecvError::Disconnected) => Err(SERVICE),
            };
            self.request = None;
            self.error = None;
            match result {
                Ok(Response::Select(options)) => {
                    // 同名城市尚未确定，旧预报不能再作为当前地点的实况。
                    self.forecast = None;
                    self.options = options;
                }
                Ok(Response::Data(data)) => {
                    self.options.clear();
                    self.forecast = Some(data);
                }
                Err(e) => self.error = Some(e),
            }
            if weather_open {
                out.push(Effect::Refresh);
            }
        }
        let alerts = ctx.on("calendar_weather_alert");
        let period = if self.error.is_some() { RETRY } else { FRESH };
        let wanted = weather_open || alerts || ctx.on("calendar_weather_strip");
        if wanted && self.options.is_empty() && self.last.is_none_or(|v| v.elapsed() >= period) {
            self.load(ctx);
            if weather_open {
                out.push(Effect::Refresh);
            }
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

    /// 已保存到模块的地点经过轮询校验。偏好刚变化时先独立校验新值。
    fn configured(&self, city: &Value) -> bool {
        if self.city == *city { !self.city.is_null() } else { valid_input(city) }
    }

    fn show_on_strip(ctx: &Context<'_>) -> bool {
        ctx.on("weather") && (ctx.on("calendar_weather_strip") || ctx.page == Some(Page::CurrentWeather))
    }

    /// 设置与后台轮询可能相隔一帧。撤权或切换地点后立即拒绝旧快照。
    pub(super) fn strip_weather(&self, ctx: &Context<'_>) -> Option<WeatherNow> {
        if !Self::show_on_strip(ctx) || self.city != ctx.settings[CHOSEN] {
            return None;
        }
        Some(self.forecast.as_ref()?.now(self.error.is_some()))
    }

    pub(super) fn strip_weather_pending(&self, ctx: &Context<'_>) -> bool {
        let city = &ctx.settings[CHOSEN];
        Self::show_on_strip(ctx) && (self.city != *city || self.forecast.is_none()) && self.configured(city)
    }

    pub fn activity(&self, ctx: &Context) -> Option<Activity> {
        if !ctx.on("calendar_weather_strip") || self.error.is_some() {
            return None;
        }
        let weather = self.strip_weather(ctx)?;
        let place = &self.forecast.as_ref()?.place;
        Some(Activity::new(
            Page::Weather,
            8,
            format!("{}  {}", place, weather.temperature_label()),
            1,
        ))
    }

    /// 页面可能先于下一次轮询打开。切换城市或撤销权限后不能短暂显示旧地点的天气。
    pub fn rows(&self, ctx: &Context, page: Page, rows: &mut Vec<Row>) {
        let compact = page == Page::CurrentWeather;
        if !ctx.on("weather") {
            if !compact {
                rows.push(Row::heading(t("Weather")));
            }
            rows.push(Row::item(
                PERMISSION,
                t("Enable online weather"),
                t("Choose a city or use your location for Open-Meteo."),
            ));
            return;
        }
        let city = &ctx.settings[CHOSEN];
        let same_city = self.city == *city;
        let configured = self.configured(city);
        if same_city {
            self.forecast_rows(rows, compact);
        } else {
            if !compact {
                rows.push(Row::heading(t("Weather")));
            }
            if configured {
                rows.push(Row::text(t("Updating forecast…")));
            }
        }
        let refresh = if same_city && self.error.is_some() && self.request.is_none() {
            t("Retry")
        } else {
            t("Refresh")
        };
        if compact && configured {
            rows.push(Row::buttons([
                (REFRESH, refresh),
                (FORECAST_SETTINGS, t("Forecast and settings")),
            ]));
        } else {
            Self::location_rows(ctx, rows, configured, refresh);
        }
        rows.push(Row::text("Open-Meteo · GeoNames"));
    }

    /// 首次选城和完整天气工具共用位置入口，不在实况页重复常规设置。
    fn location_rows(ctx: &Context, rows: &mut Vec<Row>, configured: bool, refresh: &str) {
        let city = &ctx.settings[CHOSEN];
        let automatic = use_current(city);
        let name = city
            .as_str()
            .or_else(|| city["name"].as_str())
            .unwrap_or_default();
        if configured {
            let clear = if automatic { t("Stop using location") } else { t("Remove city") };
            rows.push(Row::buttons([(REFRESH, refresh), (CLEAR, clear)]));
        }
        if !automatic {
            rows.push(Row::item(
                CURRENT,
                t("Use current location"),
                t("Send rounded coordinates to Open-Meteo"),
            ));
        }
        rows.push(Row::item(
            CITY,
            t("City"),
            if automatic {
                t("Current location")
            } else if name.is_empty() {
                t("Enter a city or region")
            } else {
                name
            },
        ));
        if configured {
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
    }

    /// 实况页使用天气卡，完整工具页保留预报详情和可展开的逐日数据。
    fn forecast_rows(&self, rows: &mut Vec<Row>, compact: bool) {
        if let Some(data) = &self.forecast {
            if compact {
                rows.push(Row::Weather(Box::new(data.card(self.error.is_some()))));
            } else {
                rows.push(Row::heading(format!("{:.1} °C · {}", data.temperature, describe(data.code))));
                rows.push(Row::text(data.place.clone()));
            }
        } else if !compact {
            rows.push(Row::heading(t("Weather")));
        }
        let awaiting_first_poll = !self.city.is_null()
            && self.forecast.is_none()
            && self.options.is_empty()
            && self.error.is_none();
        if self.request.is_some() || awaiting_first_poll {
            rows.push(Row::text(t("Updating forecast…")));
        } else if let Some(error) = self.error {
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
        if compact {
            return;
        }
        if let Some(data) = &self.forecast {
            rows.push(Row::text(format!("{}   {}", data.checked, data.zone)));
            rows.push(Row::text(format!(
                "{} {} · {} {}",
                t("Feels like"),
                measurement(data.feels, " °C"),
                t("Humidity"),
                data.humidity.map_or_else(|| "—".into(), |n| format!("{n}%")),
            )));
            rows.push(Row::text(format!(
                "{} {} · {} {}",
                t("Wind"),
                measurement(data.wind, " km/h"),
                t("Precipitation amount"),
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
            if data.daily.is_empty() {
                return;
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
    }

    pub fn act(&mut self, ctx: &Context, action: Action) -> Vec<Effect> {
        if matches!(action, Action::Click(PERMISSION)) {
            return vec![Effect::Open(Page::Permissions)];
        }
        if !ctx.on("weather") {
            return vec![];
        }
        match action {
            Action::Click(FORECAST_SETTINGS) => vec![Effect::Open(Page::Weather)],
            Action::Click(CURRENT) => {
                self.clear();
                vec![Effect::Set(CHOSEN.into(), json!({"current":true}))]
            }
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
                if self.city == ctx.settings[CHOSEN]
                    && (self.error.is_some() || self.last.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)))
                {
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
pub(super) mod tests {
    use super::super::{Calendar, Module};
    use super::*;

    fn context(settings: &Value) -> Context<'_> {
        Context {
            host: 0,
            window: 0,
            page: Some(Page::CurrentWeather),
            settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        }
    }

    fn sample_city() -> City {
        City {
            name: "杭州".into(),
            lat: 30.27,
            lon: 120.15,
        }
    }

    fn sample_weather() -> Weather {
        let city = sample_city();
        let raw = json!({
            "timezone": "Asia/Shanghai",
            "current": {
                "time":"2026-10-12T09:30", "temperature_2m":21.0, "weather_code":3, "is_day":1,
                "apparent_temperature":22.0, "relative_humidity_2m":68,
                "wind_speed_10m":9.4, "precipitation":0.0
            },
            "daily": {"time":["2026-10-12"], "temperature_2m_max":[25.0], "temperature_2m_min":[16.0]}
        });
        Weather {
            city: json!(city.name),
            forecast: Some(parse(&city, &raw).unwrap()),
            ..Weather::default()
        }
    }

    /// 离屏预览与回归测试共用真实的天气页面，不读取位置或发起天气请求。
    pub(crate) fn sample_weather_rows() -> Vec<Row> {
        let calendar = Calendar { forecast: sample_weather(), ..Calendar::default() };
        let settings = json!({"weather":true, "calendar_city":calendar.forecast.city});
        calendar.rows(&context(&settings), Page::CurrentWeather)
    }

    #[test]
    fn current_weather_shows_conditions_and_links_to_the_full_tool() {
        let rows = sample_weather_rows();
        let [Row::Weather(card), Row::Buttons(actions), Row::Text(source)] = rows.as_slice() else {
            panic!("{rows:?}")
        };
        assert_eq!(card.now.temperature, 21.0);
        assert_eq!(card.now.condition, t("Cloudy"));
        assert_eq!(card.now.code, Some(3));
        assert!(card.now.is_day && !card.now.stale);
        assert_eq!(card.place, "杭州");
        assert_eq!(card.checked, "2026-10-12 09:30");
        assert_eq!(card.feels, "22.0 °C");
        assert_eq!(card.humidity, "68%");
        assert_eq!(card.wind, "9.4 km/h");
        assert_eq!(card.precipitation, "0.0 mm");
        assert_eq!((card.low, card.high), (Some(16.), Some(25.)));
        assert!(source.contains("Open-Meteo"));
        assert!(matches!(actions.as_slice(), [(REFRESH, _), (FORECAST_SETTINGS, _)]));

        let settings = json!({"weather":true, "calendar_city":"杭州"});
        let mut calendar = Calendar { forecast: sample_weather(), ..Calendar::default() };
        assert_eq!(calendar.strip_weather(&context(&settings)).unwrap(), card.now);
        let effects = calendar.act(&context(&settings), Page::CurrentWeather, Action::Click(FORECAST_SETTINGS));
        assert!(matches!(effects.as_slice(), [Effect::Open(Page::Weather)]));
    }

    #[test]
    fn strip_weather_respects_the_display_switch_and_current_location() {
        let mut calendar = Calendar { forecast: sample_weather(), ..Calendar::default() };
        calendar.forecast.city = json!({"current":true});
        let data = calendar.forecast.forecast.as_mut().unwrap();
        data.place = t("Current location").into();
        let expected = data.now(false);
        let visible = json!({"weather":true, "calendar_city":{"current":true}, "calendar_weather_strip":true});
        let hidden = json!({"weather":true, "calendar_city":{"current":true}});
        let mut ctx = Context { page: None, ..context(&visible) };
        assert_eq!(calendar.strip_weather(&ctx).as_ref(), Some(&expected));
        assert!(!calendar.strip_weather_pending(&ctx));
        ctx.settings = &hidden;
        assert!(calendar.strip_weather(&ctx).is_none());
        ctx.page = Some(Page::Weather);
        assert!(calendar.strip_weather(&ctx).is_none());
        ctx.page = Some(Page::CurrentWeather);
        assert_eq!(calendar.strip_weather(&ctx), Some(expected));
        ctx.enabled = false;
        assert!(calendar.strip_weather(&ctx).is_none());
    }

    #[test]
    fn pending_temperature_requires_a_selected_location_and_visible_weather() {
        let calendar = Calendar::default();
        let enabled = json!({"weather":true, "calendar_weather_strip":true, "calendar_city":{"current":true}});
        let ctx = Context { page: None, ..context(&enabled) };
        assert!(calendar.strip_weather(&ctx).is_none());
        assert!(calendar.strip_weather_pending(&ctx));
        for invalid in [
            json!({"calendar_weather_strip":true, "calendar_city":"杭州"}),
            json!({"weather":true, "calendar_weather_strip":true}),
            json!({"weather":true, "calendar_weather_strip":true, "calendar_city":" "}),
            json!({"weather":true, "calendar_weather_strip":true, "calendar_city":{"name":"A","latitude":99,"longitude":3}}),
        ] {
            assert!(!calendar.strip_weather_pending(&context(&invalid)));
        }
        let hidden = json!({"weather":true, "calendar_city":"杭州"});
        assert!(!calendar.strip_weather_pending(&Context { page: None, ..context(&hidden) }));
        assert!(calendar.strip_weather_pending(&context(&hidden)));
    }

    #[test]
    fn daylight_uses_the_service_flag_then_the_forecast_city_time() {
        let city = sample_city();
        let path = forecast_path(&city);
        let current = path.split("&current=").nth(1).unwrap().split('&').next().unwrap();
        for field in ["temperature_2m", "weather_code", "is_day"] {
            assert!(current.split(',').any(|key| key == field));
        }
        assert!(path.contains("timezone=auto"));
        let mut raw = json!({"current":{"time":"2027-01-01T17:20", "temperature_2m":-2.3, "is_day":0}});
        let night = parse(&city, &raw).unwrap();
        assert!(!night.is_day);
        assert_eq!(night.temperature, -2.3);
        assert_eq!(night.code, None);
        let card = night.card(false);
        assert_eq!((card.high, card.low), (None, None));
        assert_eq!(card.humidity, "—");
        raw["current"]["is_day"] = Value::Null;
        assert!(parse(&city, &raw).unwrap().is_day);
        raw["current"]["time"] = json!("2027-01-01T23:40");
        assert!(!parse(&city, &raw).unwrap().is_day);
        raw["current"]["is_day"] = json!(1);
        assert!(parse(&city, &raw).unwrap().is_day);
        raw["current"]["temperature_2m"] = Value::Null;
        assert!(parse(&city, &raw).is_none());
    }

    #[test]
    fn daily_range_belongs_to_the_observation_date() {
        let city = sample_city();
        let mut raw = json!({
            "current":{"time":"2027-01-01T00:15", "temperature_2m":-2.3},
            "daily":{"time":["2026-12-31","2027-01-01"], "temperature_2m_max":[6,3], "temperature_2m_min":[2,-4]}
        });
        let card = parse(&city, &raw).unwrap().card(false);
        assert_eq!((card.low, card.high), (Some(-4.), Some(3.)));
        raw["daily"]["temperature_2m_min"][1] = json!(7);
        let inverted = parse(&city, &raw).unwrap().card(false);
        assert_eq!((inverted.low, inverted.high), (None, None));
        raw["current"]["time"] = json!("2027-01-02T00:15");
        let absent = parse(&city, &raw).unwrap().card(false);
        assert_eq!((absent.low, absent.high), (None, None));
    }

    #[test]
    fn current_weather_refreshes_when_the_worker_returns() {
        let settings = json!({"weather":true, "calendar_city":"杭州"});
        let ctx = context(&settings);
        let mut weather = sample_weather();
        let (tx, rx) = mpsc::channel();
        weather.request = Some((rx, Arc::new(AtomicBool::new(false))));
        weather.last = Some(Instant::now());
        let forecast = weather.forecast.take().unwrap();
        let mut rows = Vec::new();
        weather.rows(&ctx, Page::CurrentWeather, &mut rows);
        assert!(matches!(rows.first(), Some(Row::Text(status)) if status == t("Updating forecast…")));
        assert!(tx.send(Ok(Response::Data(forecast))).is_ok());
        assert!(matches!(weather.poll(&ctx).as_slice(), [Effect::Refresh]));
        assert!(weather.forecast.is_some() && weather.request.is_none());
    }

    #[test]
    fn current_weather_precedes_settings_and_world_clocks() {
        let calendar = Calendar { forecast: sample_weather(), ..Calendar::default() };
        let settings = json!({"weather":true, "calendar_city":"杭州"});
        let ctx = Context { page: Some(Page::Weather), ..context(&settings) };
        let rows = calendar.rows(&ctx, Page::Weather);
        assert!(matches!(rows.as_slice(), [Row::Heading(conditions), Row::Text(place), ..]
            if conditions.contains("21.0 °C") && conditions.contains(t("Cloudy")) && place == "杭州"));
        assert!(rows.iter().any(|r| matches!(r, Row::Item { id: DAILY, .. })));
        assert!(rows.iter().any(|r| matches!(r, Row::Item { id: CITY, .. })));
        assert!(rows.iter().any(|r| matches!(r, Row::Toggle { title, .. } if title == t("World clocks"))));
    }

    #[test]
    fn changed_location_or_permission_hides_previous_weather_before_polling() {
        let calendar = Calendar { forecast: sample_weather(), ..Calendar::default() };
        let disabled = json!({"calendar_city":"杭州", "calendar_weather_strip":true});
        let rows = calendar.rows(&context(&disabled), Page::CurrentWeather);
        assert!(matches!(rows.as_slice(), [Row::Item { id: PERMISSION, .. }]));
        assert!(calendar.strip_weather(&context(&disabled)).is_none());

        let unset = json!({"weather":true});
        let rows = calendar.rows(&context(&unset), Page::CurrentWeather);
        assert!(matches!(rows.as_slice(),
            [Row::Item { id: CURRENT, .. }, Row::Item { id: CITY, .. }, ..]));

        let changed = json!({"weather":true, "calendar_city":"北京", "calendar_weather_strip":true});
        let rows = calendar.rows(&context(&changed), Page::CurrentWeather);
        assert!(matches!(rows.as_slice(), [Row::Text(status), ..]
            if status == t("Updating forecast…")));
        assert!(!rows.iter().any(|r| matches!(r, Row::Weather(_))));
        assert!(calendar.strip_weather(&context(&changed)).is_none());
        assert!(calendar.strip_weather_pending(&context(&changed)));
        assert!(calendar.forecast.activity(&context(&changed)).is_none());
    }

    #[test]
    fn failed_refresh_labels_the_cached_forecast_and_offers_retry() {
        let settings = json!({"weather":true, "calendar_city":"杭州"});
        let mut weather = sample_weather();
        weather.error = Some(SERVICE);
        let mut rows = Vec::new();
        weather.rows(&context(&settings), Page::CurrentWeather, &mut rows);
        assert!(matches!(rows.as_slice(), [Row::Weather(card), Row::Text(error), Row::Text(note), ..]
            if card.now.stale && error == t(SERVICE) && note == t("Showing the last successful forecast")));
        let cached = weather.strip_weather(&context(&settings)).unwrap();
        assert!(cached.stale && cached.temperature == 21.0);
        assert!(!weather.strip_weather_pending(&context(&settings)));
        assert!(rows.iter().any(|r| matches!(r, Row::Buttons(actions)
            if actions.iter().any(|(id, label)| *id == REFRESH && label == t("Retry")))));
    }

    #[test]
    fn current_location_requires_permission_and_can_be_replaced_by_a_city() {
        let mut weather = Weather::default();
        let settings = json!({});
        let enabled = json!({"weather":true});
        let mut ctx = context(&settings);
        assert!(weather.act(&ctx, Action::Click(CURRENT)).is_empty());
        assert!(!valid_input(&Value::Null));
        assert!(!use_current(&json!("Current location")));
        ctx.settings = &enabled;
        let effects = weather.act(&ctx, Action::Click(CURRENT));
        let [Effect::Set(key, mode)] = effects.as_slice() else { panic!() };
        assert_eq!(key, CHOSEN);
        assert_eq!(*mode, json!({"current":true}));
        assert!(valid_input(mode));

        let automatic = json!({"weather":true,"calendar_city":mode});
        ctx.settings = &automatic;
        weather.city = mode.clone();
        weather.error = Some(NO_LOCATION);
        let mut rows = Vec::new();
        weather.rows(&ctx, Page::CurrentWeather, &mut rows);
        assert!(rows.iter().any(|r| matches!(r, Row::Text(s) if s == t(NO_LOCATION))));
        let (_, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        weather.request = Some((rx, stop.clone()));
        let effects = weather.act(&ctx, Action::Edited(CITY, "北京".into()));
        assert!(matches!(effects.as_slice(), [Effect::Set(k, city)] if k == CHOSEN && city == "北京"));
        assert!(stop.load(Ordering::Acquire));
        assert!(weather.error.is_none());
    }

    #[test]
    fn manual_city_query_components_are_encoded() {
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
