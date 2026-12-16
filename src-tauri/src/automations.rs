use crate::config;
use chrono::{
    DateTime, Datelike, Days, Local, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Timelike,
    Weekday,
};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const WEEKDAYS: [&str; 7] = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"];
const NO_CATCHUP_GRACE_MS: i64 = 5 * 60 * 1000;
const LEGACY_CREATED_AT: &str = "1970-01-01T00:00:00.000Z";

fn file_path() -> PathBuf {
    let dest = config::app_root().join("automations.json");
    let _ = config::copy_file_if_absent(&config::engine_home().join("automations.json"), &dest);
    dest
}

pub fn queue_dir() -> PathBuf {
    config::app_root().join("automation-queue")
}

fn ensure_queue_dir() -> Result<(), String> {
    fs::create_dir_all(queue_dir()).map_err(|err| err.to_string())
}

fn number(value: Option<&Value>) -> Option<i64> {
    value.and_then(|item| {
        item.as_i64()
            .or_else(|| item.as_f64().map(|value| value.round() as i64))
    })
}

fn clamp_num(value: Option<&Value>, min: i64, max: i64, fallback: i64) -> i64 {
    number(value)
        .map(|value| value.clamp(min, max))
        .unwrap_or(fallback)
}

fn normalize_days(value: Option<&Value>) -> Vec<String> {
    let mut days = Vec::new();
    if let Some(items) = value.and_then(Value::as_array) {
        for item in items {
            let Some(day) = item.as_str() else {
                continue;
            };
            let day = day.trim().to_ascii_uppercase();
            if WEEKDAYS.contains(&day.as_str()) && !days.contains(&day) {
                days.push(day);
            }
        }
    }
    days.sort_by_key(|day| WEEKDAYS.iter().position(|item| item == day).unwrap_or(0));
    days
}

fn schedule_hm(schedule: &Value) -> (i64, i64) {
    if let Some(time) = schedule.get("time").and_then(Value::as_str) {
        if let Some((hour, minute)) = time.split_once(':') {
            let hour = hour.trim().parse::<i64>().unwrap_or(9).clamp(0, 23);
            let minute = minute.trim().parse::<i64>().unwrap_or(0).clamp(0, 59);
            return (hour, minute);
        }
    }
    (
        clamp_num(schedule.get("hour"), 0, 23, 9),
        clamp_num(schedule.get("minute"), 0, 59, 0),
    )
}
fn normalize_schedule(input: &Value) -> Result<Value, String> {
    let kind = input
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("daily")
        .to_ascii_lowercase();
    match kind.as_str() {
        "interval" => Ok(json!({
            "kind": "interval",
            "minutes": clamp_num(input.get("minutes"), 1, 10080, 60),
        })),
        "hourly" => Ok(json!({
            "kind": "hourly",
            "intervalHours": clamp_num(
                input.get("intervalHours").or_else(|| input.get("hours")),
                1,
                24,
                1,
            ),
            "days": normalize_days(input.get("days")),
        })),
        "once" => {
            let at = input
                .get("at")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "一次性任务需要有效的时间".to_string())?;
            if parse_datetime_ms(at).is_none() {
                return Err("一次性任务的时间格式无效".into());
            }
            Ok(json!({ "kind": "once", "at": at }))
        }
        "weekdays" => {
            let (hour, minute) = schedule_hm(input);
            Ok(json!({ "kind": "weekdays", "hour": hour, "minute": minute }))
        }
        "weekly" => {
            let mut days = normalize_days(input.get("days"));
            if days.is_empty() {
                days.push("MO".into());
            }
            let (hour, minute) = schedule_hm(input);
            Ok(json!({ "kind": "weekly", "days": days, "hour": hour, "minute": minute }))
        }
        _ => {
            let (hour, minute) = schedule_hm(input);
            Ok(json!({ "kind": "daily", "hour": hour, "minute": minute }))
        }
    }
}
fn normalize_item(input: &Value, fallback: Option<&Value>) -> Result<Value, String> {
    let id = input
        .get("id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            fallback
                .and_then(|item| item.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("auto-{}", now_ms()));
    let name = input
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            fallback
                .and_then(|item| item.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "未命名自动化".into());
    let prompt = input
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            fallback
                .and_then(|item| item.get("prompt"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .ok_or_else(|| "自动化需要提示词".to_string())?;
    let schedule = normalize_schedule(
        input
            .get("schedule")
            .or_else(|| fallback.and_then(|item| item.get("schedule")))
            .unwrap_or(&json!({ "kind": "daily", "hour": 9, "minute": 0 })),
    )?;
    let cwd = input
        .get("cwd")
        .and_then(Value::as_str)
        .or_else(|| {
            fallback
                .and_then(|item| item.get("cwd"))
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    let created_at = input
        .get("createdAt")
        .and_then(Value::as_str)
        .or_else(|| {
            fallback
                .and_then(|item| item.get("createdAt"))
                .and_then(Value::as_str)
        })
        .unwrap_or(LEGACY_CREATED_AT);
    Ok(json!({
        "id": id,
        "name": name,
        "prompt": prompt,
        "cwd": cwd,
        "enabled": input
            .get("enabled")
            .and_then(Value::as_bool)
            .or_else(|| fallback.and_then(|item| item.get("enabled")).and_then(Value::as_bool))
            .unwrap_or(true),
        "schedule": schedule,
        "createdAt": created_at,
        "catchUp": input
            .get("catchUp")
            .and_then(Value::as_bool)
            .or_else(|| fallback.and_then(|item| item.get("catchUp")).and_then(Value::as_bool))
            .unwrap_or(true),
        "lastRunAt": input.get("lastRunAt").cloned().or_else(|| fallback.and_then(|item| item.get("lastRunAt")).cloned()).unwrap_or(Value::Null),
        "lastThreadId": input.get("lastThreadId").cloned().or_else(|| fallback.and_then(|item| item.get("lastThreadId")).cloned()).unwrap_or(Value::Null),
        "lastError": input.get("lastError").and_then(Value::as_str).unwrap_or(""),
    }))
}
fn read_document() -> Result<Vec<Value>, String> {
    let file = file_path();
    if !file.exists() {
        return Ok(Vec::new());
    }
    let raw: Value =
        serde_json::from_str(&fs::read_to_string(&file).map_err(|err| err.to_string())?)
            .map_err(|err| format!("{} 不是有效 JSON：{err}", file.display()))?;
    let items = raw
        .get("automations")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| raw.as_array().cloned())
        .unwrap_or_default();
    Ok(items
        .iter()
        .filter_map(|item| normalize_item(item, None).ok())
        .collect())
}

fn write_document(items: Vec<Value>) -> Result<(), String> {
    let file = file_path();
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    fs::write(
        file,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({ "automations": items }))
                .map_err(|err| err.to_string())?
        ),
    )
    .map_err(|err| err.to_string())
}

fn parse_datetime_ms(value: &str) -> Option<i64> {
    let trimmed = value.trim();
    if let Ok(number) = trimmed.parse::<i64>() {
        if number > 1_000_000_000_000 {
            return Some(number);
        }
        if number > 1_000_000_000 {
            return Some(number * 1000);
        }
    }
    if let Ok(parsed) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(parsed.timestamp_millis());
    }
    for format in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, format) {
            return Local
                .from_local_datetime(&naive)
                .earliest()
                .map(|value| value.timestamp_millis());
        }
    }
    None
}

fn iso_now() -> String {
    Local::now()
        .to_utc()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis())
        .unwrap_or(0)
}

fn last_run_ms(item: &Value) -> Option<i64> {
    item.get("lastRunAt")
        .and_then(Value::as_str)
        .and_then(parse_datetime_ms)
}

fn created_at_ms(item: &Value) -> i64 {
    item.get("createdAt")
        .and_then(Value::as_str)
        .and_then(parse_datetime_ms)
        .unwrap_or(0)
}

fn catch_up(item: &Value) -> bool {
    item.get("catchUp").and_then(Value::as_bool).unwrap_or(true)
}

fn schedule_kind(schedule: &Value) -> &str {
    schedule
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("daily")
}

fn weekday_code(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "MO",
        Weekday::Tue => "TU",
        Weekday::Wed => "WE",
        Weekday::Thu => "TH",
        Weekday::Fri => "FR",
        Weekday::Sat => "SA",
        Weekday::Sun => "SU",
    }
}

fn day_matches(day: Weekday, days: &[String]) -> bool {
    if days.is_empty() {
        return true;
    }
    let code = weekday_code(day);
    days.iter().any(|item| item == code)
}

fn weekday_days() -> Vec<String> {
    vec![
        "MO".into(),
        "TU".into(),
        "WE".into(),
        "TH".into(),
        "FR".into(),
    ]
}

fn local_occurrence(date: NaiveDate, hour: i64, minute: i64) -> Option<i64> {
    let naive = date.and_hms_opt(hour as u32, minute as u32, 0)?;
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|value| value.timestamp_millis())
}
fn previous_occurrence(schedule: &Value, now: i64) -> Option<i64> {
    let kind = schedule_kind(schedule);
    if !matches!(kind, "daily" | "weekdays" | "weekly") {
        return None;
    }
    let now_local = Local.timestamp_millis_opt(now).single()?;
    let today = now_local.date_naive();
    let (hour, minute) = schedule_hm(schedule);
    let days = match kind {
        "weekdays" => weekday_days(),
        "weekly" => normalize_days(schedule.get("days")),
        _ => Vec::new(),
    };
    for offset in 0..=7 {
        let date = today - Days::new(offset);
        if !day_matches(date.weekday(), &days) {
            continue;
        }
        let candidate = local_occurrence(date, hour, minute)?;
        if candidate <= now {
            return Some(candidate);
        }
    }
    None
}

fn next_occurrence_after(schedule: &Value, after: i64) -> Option<i64> {
    let kind = schedule_kind(schedule);
    if !matches!(kind, "daily" | "weekdays" | "weekly") {
        return None;
    }
    let after_local = Local.timestamp_millis_opt(after).single()?;
    let today = after_local.date_naive();
    let (hour, minute) = schedule_hm(schedule);
    let days = match kind {
        "weekdays" => weekday_days(),
        "weekly" => normalize_days(schedule.get("days")),
        _ => Vec::new(),
    };
    for offset in 0..=7 {
        let date = today + Days::new(offset);
        if !day_matches(date.weekday(), &days) {
            continue;
        }
        let candidate = local_occurrence(date, hour, minute)?;
        if candidate > after {
            return Some(candidate);
        }
    }
    None
}

fn next_hourly(item: &Value, schedule: &Value, now: i64) -> Option<i64> {
    let step = clamp_num(schedule.get("intervalHours"), 1, 24, 1) * 60 * 60 * 1000;
    let base = last_run_ms(item).unwrap_or_else(|| created_at_ms(item));
    let mut candidate = base + step;
    if candidate < now {
        candidate = now;
    }
    let days = normalize_days(schedule.get("days"));
    if days.is_empty() {
        return Some(candidate);
    }
    let local = Local.timestamp_millis_opt(candidate).single()?;
    let hour = i64::from(local.hour());
    let minute = i64::from(local.minute());
    let mut date = local.date_naive();
    for _ in 0..=7 {
        if day_matches(date.weekday(), &days) {
            if let Some(value) = local_occurrence(date, hour, minute) {
                if value >= candidate {
                    return Some(value);
                }
            }
        }
        date = date + Days::new(1);
    }
    None
}
fn is_due(item: &Value, now: i64) -> bool {
    if item.get("enabled").and_then(Value::as_bool) == Some(false) {
        return false;
    }
    let Some(schedule) = item.get("schedule") else {
        return false;
    };
    match schedule_kind(schedule) {
        "once" => {
            if last_run_ms(item).is_some() {
                return false;
            }
            schedule
                .get("at")
                .and_then(Value::as_str)
                .and_then(parse_datetime_ms)
                .map(|at| at <= now)
                .unwrap_or(false)
        }
        "interval" => {
            let minutes = clamp_num(schedule.get("minutes"), 1, 10080, 60);
            match last_run_ms(item) {
                None => true,
                Some(last) => now >= last + minutes * 60 * 1000,
            }
        }
        "hourly" => {
            let step = clamp_num(schedule.get("intervalHours"), 1, 24, 1) * 60 * 60 * 1000;
            let base = last_run_ms(item).unwrap_or_else(|| created_at_ms(item));
            if now < base + step {
                return false;
            }
            let days = normalize_days(schedule.get("days"));
            if days.is_empty() {
                return true;
            }
            Local
                .timestamp_millis_opt(now)
                .single()
                .map(|value| day_matches(value.weekday(), &days))
                .unwrap_or(false)
        }
        _ => {
            let Some(previous) = previous_occurrence(schedule, now) else {
                return false;
            };
            let base = last_run_ms(item).unwrap_or_else(|| created_at_ms(item));
            if base >= previous {
                false
            } else if catch_up(item) {
                true
            } else {
                now - previous <= NO_CATCHUP_GRACE_MS
            }
        }
    }
}

fn next_run_at(item: &Value, now: i64) -> Option<i64> {
    if item.get("enabled").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let schedule = item.get("schedule")?;
    match schedule_kind(schedule) {
        "once" => {
            if last_run_ms(item).is_some() {
                return None;
            }
            schedule
                .get("at")
                .and_then(Value::as_str)
                .and_then(parse_datetime_ms)
        }
        "interval" => {
            let minutes = clamp_num(schedule.get("minutes"), 1, 10080, 60);
            Some(match last_run_ms(item) {
                None => now,
                Some(last) => last + minutes * 60 * 1000,
            })
        }
        "hourly" => next_hourly(item, schedule, now),
        _ => {
            if is_due(item, now) {
                previous_occurrence(schedule, now).or(Some(now))
            } else {
                next_occurrence_after(schedule, now)
            }
        }
    }
}
fn describe_days(days: &[String]) -> String {
    let labels = days
        .iter()
        .map(|day| match day.as_str() {
            "MO" => "周一",
            "TU" => "周二",
            "WE" => "周三",
            "TH" => "周四",
            "FR" => "周五",
            "SA" => "周六",
            "SU" => "周日",
            _ => "",
        })
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    labels.join("、")
}

fn describe(item: &Value) -> String {
    let schedule = item.get("schedule").cloned().unwrap_or(json!({}));
    let (hour, minute) = schedule_hm(&schedule);
    match schedule_kind(&schedule) {
        "interval" => format!(
            "每 {} 分钟",
            clamp_num(schedule.get("minutes"), 1, 10080, 60)
        ),
        "hourly" => {
            let days = normalize_days(schedule.get("days"));
            let suffix = if days.is_empty() {
                String::new()
            } else {
                format!("（{}）", describe_days(&days))
            };
            format!(
                "每 {} 小时{}",
                clamp_num(schedule.get("intervalHours"), 1, 24, 1),
                suffix
            )
        }
        "once" => format!(
            "一次 · {}",
            schedule
                .get("at")
                .and_then(Value::as_str)
                .unwrap_or("")
                .replace('T', " ")
                .chars()
                .take(16)
                .collect::<String>()
        ),
        "weekdays" => format!("工作日 {hour:02}:{minute:02}"),
        "weekly" => format!(
            "每周 {} {hour:02}:{minute:02}",
            describe_days(&normalize_days(schedule.get("days")))
        ),
        _ => format!("每天 {hour:02}:{minute:02}"),
    }
}

fn iso_from_ms(value: i64) -> Option<String> {
    Local
        .timestamp_millis_opt(value)
        .single()
        .map(|date| date.to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn decorate(items: Vec<Value>) -> Value {
    let now = now_ms() as i64;
    json!({
        "file": file_path().display().to_string(),
        "queue": queue_dir().display().to_string(),
        "automations": items.into_iter().map(|item| {
            let mut object = item;
            let next = next_run_at(&object, now);
            let due = is_due(&object, now);
            object.as_object_mut().unwrap().insert("nextRunAt".into(), json!(next));
            object.as_object_mut().unwrap().insert("nextRunAtIso".into(), json!(next.and_then(iso_from_ms)));
            object.as_object_mut().unwrap().insert("due".into(), json!(due));
            let label = describe(&object);
            object.as_object_mut().unwrap().insert("scheduleLabel".into(), json!(label));
            object
        }).collect::<Vec<_>>(),
    })
}

fn write_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub fn list() -> Result<Value, String> {
    Ok(decorate(read_document()?))
}

pub fn upsert(input: &Value) -> Result<Value, String> {
    let _guard = write_lock().lock().unwrap_or_else(|err| err.into_inner());
    let mut items = read_document()?;
    let id = input.get("id").and_then(Value::as_str).unwrap_or("");
    let existing = items
        .iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
        .cloned();
    let mut item = normalize_item(input, existing.as_ref())?;
    let schedule_changed = existing
        .as_ref()
        .map(|entry| entry.get("schedule") != item.get("schedule"))
        .unwrap_or(false);
    if existing.is_none() || schedule_changed {
        item.as_object_mut()
            .unwrap()
            .insert("createdAt".into(), json!(iso_now()));
        item.as_object_mut()
            .unwrap()
            .insert("lastRunAt".into(), Value::Null);
    }
    if let Some(existing) = existing {
        let id = existing.get("id").and_then(Value::as_str).unwrap_or("");
        items = items
            .into_iter()
            .map(|entry| {
                if entry.get("id").and_then(Value::as_str) == Some(id) {
                    let mut next = item.clone();
                    next.as_object_mut().unwrap().insert(
                        "lastThreadId".into(),
                        existing.get("lastThreadId").cloned().unwrap_or(Value::Null),
                    );
                    if !schedule_changed {
                        next.as_object_mut().unwrap().insert(
                            "lastRunAt".into(),
                            existing.get("lastRunAt").cloned().unwrap_or(Value::Null),
                        );
                        next.as_object_mut().unwrap().insert(
                            "createdAt".into(),
                            existing
                                .get("createdAt")
                                .cloned()
                                .unwrap_or_else(|| json!(iso_now())),
                        );
                    }
                    next
                } else {
                    entry
                }
            })
            .collect();
    } else {
        items.push(item);
    }
    write_document(items)?;
    list()
}

pub fn remove(id: &str) -> Result<Value, String> {
    let _guard = write_lock().lock().unwrap_or_else(|err| err.into_inner());
    let items: Vec<Value> = read_document()?
        .into_iter()
        .filter(|item| item.get("id").and_then(Value::as_str) != Some(id))
        .collect();
    write_document(items)?;
    list()
}

pub fn mark_run(id: &str, thread_id: Option<&str>, error: Option<&str>) -> Result<Value, String> {
    let _guard = write_lock().lock().unwrap_or_else(|err| err.into_inner());
    let now = iso_now();
    let items = read_document()?
        .into_iter()
        .map(|mut item| {
            if item.get("id").and_then(Value::as_str) == Some(id) {
                item.as_object_mut()
                    .unwrap()
                    .insert("lastRunAt".into(), json!(now));
                if let Some(thread) = thread_id {
                    item.as_object_mut()
                        .unwrap()
                        .insert("lastThreadId".into(), json!(thread));
                }
                item.as_object_mut()
                    .unwrap()
                    .insert("lastError".into(), json!(error.unwrap_or("")));
            }
            item
        })
        .collect();
    write_document(items)?;
    list()
}

pub fn due_items() -> Result<Vec<Value>, String> {
    let now = now_ms() as i64;
    Ok(read_document()?
        .into_iter()
        .filter(|item| is_due(item, now))
        .collect())
}

pub fn get(id: &str) -> Result<Value, String> {
    read_document()?
        .into_iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
        .ok_or_else(|| "找不到这条自动化".into())
}
fn valid_queue_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

pub fn pending_requests() -> Vec<(PathBuf, Value)> {
    let Ok(entries) = fs::read_dir(queue_dir()) else {
        return Vec::new();
    };
    let mut requests = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        let Some(id) = name.strip_suffix(".request.json") else {
            continue;
        };
        if !valid_queue_id(id) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            let _ = fs::remove_file(&path);
            continue;
        };
        requests.push((path, value));
    }
    requests.sort_by(|left, right| left.0.cmp(&right.0));
    requests
}

pub fn write_response(id: &str, result: &Result<Value, String>) -> Result<(), String> {
    if !valid_queue_id(id) {
        return Err("队列请求 id 无效".into());
    }
    ensure_queue_dir()?;
    let payload = match result {
        Ok(value) => json!({ "ok": true, "result": value }),
        Err(error) => json!({ "ok": false, "error": error }),
    };
    let path = queue_dir().join(format!("{id}.response.json"));
    let temp = queue_dir().join(format!("{id}.response.tmp"));
    fs::write(
        &temp,
        format!(
            "{}\n",
            serde_json::to_string(&payload).map_err(|err| err.to_string())?
        ),
    )
    .map_err(|err| err.to_string())?;
    let _ = fs::remove_file(&path);
    fs::rename(&temp, &path).map_err(|err| err.to_string())
}

pub fn cleanup_queue(max_age_ms: u64) {
    let Ok(entries) = fs::read_dir(queue_dir()) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        if !name.ends_with(".request.json")
            && !name.ends_with(".response.json")
            && !name.ends_with(".tmp")
        {
            continue;
        }
        let stale = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .map(|age| age.as_millis() as u64 > max_age_ms)
            .unwrap_or(false);
        if stale {
            let _ = fs::remove_file(&path);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn iso_at(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> String {
        Local
            .with_ymd_and_hms(year, month, day, hour, minute, 0)
            .single()
            .unwrap()
            .to_utc()
            .to_rfc3339_opts(SecondsFormat::Millis, true)
    }

    fn ts_at(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
        Local
            .with_ymd_and_hms(year, month, day, hour, minute, 0)
            .single()
            .unwrap()
            .timestamp_millis()
    }

    fn item(schedule: Value, created: &str, last: Option<&str>) -> Value {
        normalize_item(
            &json!({
                "name": "test",
                "prompt": "run",
                "schedule": schedule,
                "createdAt": created,
                "lastRunAt": last,
            }),
            None,
        )
        .unwrap()
    }

    #[test]
    fn normalize_daily_schedule() {
        let daily = item(
            json!({ "kind": "daily", "hour": 9, "minute": 0 }),
            &iso_at(2026, 9, 10, 0, 0),
            None,
        );
        assert_eq!(daily["schedule"]["kind"], "daily");
        assert_eq!(daily["schedule"]["hour"], 9);
    }

    #[test]
    fn new_daily_task_waits_for_next_occurrence() {
        let task = item(
            json!({ "kind": "daily", "hour": 9, "minute": 0 }),
            &iso_at(2026, 9, 11, 10, 0),
            None,
        );
        assert!(!is_due(&task, ts_at(2026, 9, 11, 10, 0) + 30_000));
        assert!(is_due(&task, ts_at(2026, 9, 12, 9, 0) + 5_000));
    }

    #[test]
    fn daily_task_runs_after_scheduled_time() {
        let task = item(
            json!({ "kind": "daily", "hour": 9, "minute": 0 }),
            &iso_at(2026, 9, 10, 0, 0),
            Some(&iso_at(2026, 9, 11, 9, 0)),
        );
        assert!(!is_due(&task, ts_at(2026, 9, 11, 10, 0)));
        assert!(is_due(&task, ts_at(2026, 9, 12, 9, 0) + 5_000));
    }

    #[test]
    fn catch_up_runs_missed_daily_task() {
        let task = item(
            json!({ "kind": "daily", "hour": 9, "minute": 0 }),
            &iso_at(2026, 9, 10, 0, 0),
            None,
        );
        assert!(is_due(&task, ts_at(2026, 9, 12, 18, 0)));
    }

    #[test]
    fn catch_up_can_be_disabled() {
        let mut task = item(
            json!({ "kind": "daily", "hour": 9, "minute": 0 }),
            &iso_at(2026, 9, 10, 0, 0),
            None,
        );
        task.as_object_mut()
            .unwrap()
            .insert("catchUp".into(), json!(false));
        assert!(!is_due(&task, ts_at(2026, 9, 12, 18, 0)));
    }

    #[test]
    fn weekdays_skip_weekend() {
        let mut task = item(
            json!({ "kind": "weekdays", "hour": 9, "minute": 0 }),
            &iso_at(2026, 9, 11, 0, 0),
            None,
        );
        task.as_object_mut()
            .unwrap()
            .insert("catchUp".into(), json!(false));
        assert!(!is_due(&task, ts_at(2026, 9, 12, 9, 0) + 5_000));
        assert!(is_due(&task, ts_at(2026, 9, 14, 9, 0) + 5_000));
    }

    #[test]
    fn weekly_respects_selected_days() {
        let mut task = item(
            json!({ "kind": "weekly", "days": ["MO", "WE"], "hour": 9, "minute": 0 }),
            &iso_at(2026, 9, 11, 0, 0),
            None,
        );
        task.as_object_mut()
            .unwrap()
            .insert("catchUp".into(), json!(false));
        assert!(!is_due(&task, ts_at(2026, 9, 15, 9, 0) + 5_000));
        assert!(is_due(&task, ts_at(2026, 9, 16, 9, 0) + 5_000));
    }

    #[test]
    fn interval_first_run_is_due() {
        let task = item(
            json!({ "kind": "interval", "minutes": 30 }),
            &iso_at(2026, 9, 11, 10, 0),
            None,
        );
        assert!(is_due(&task, ts_at(2026, 9, 11, 10, 0) + 1_000));
        let mut task = task;
        let last = iso_at(2026, 9, 11, 10, 0);
        task.as_object_mut()
            .unwrap()
            .insert("lastRunAt".into(), json!(last));
        assert!(!is_due(&task, ts_at(2026, 9, 11, 10, 10)));
        assert!(is_due(&task, ts_at(2026, 9, 11, 10, 30)));
    }

    #[test]
    fn once_schedule_does_not_repeat() {
        let task = item(
            json!({ "kind": "once", "at": "2026-09-11T08:00:00Z" }),
            &iso_at(2026, 9, 10, 0, 0),
            Some(&iso_at(2026, 9, 11, 8, 0)),
        );
        assert_eq!(next_run_at(&task, ts_at(2026, 9, 11, 10, 0)), None);
        assert!(!is_due(&task, ts_at(2026, 9, 11, 10, 0)));
    }

    #[test]
    fn daily_next_run_is_future_for_new_task() {
        let task = item(
            json!({ "kind": "daily", "hour": 9, "minute": 0 }),
            &iso_at(2026, 9, 11, 10, 0),
            None,
        );
        assert_eq!(
            next_run_at(&task, ts_at(2026, 9, 11, 10, 0)),
            Some(ts_at(2026, 9, 12, 9, 0))
        );
    }

    #[test]
    fn native_time_string_is_parsed() {
        let task = item(
            json!({ "kind": "daily", "time": "09:30" }),
            &iso_at(2026, 9, 11, 10, 0),
            None,
        );
        assert_eq!(task["schedule"]["hour"], 9);
        assert_eq!(task["schedule"]["minute"], 30);
    }

    #[test]
    fn hourly_days_are_normalized() {
        let task = item(
            json!({ "kind": "hourly", "intervalHours": 2, "days": ["WE", "MO", "MO"] }),
            &iso_at(2026, 9, 11, 10, 0),
            None,
        );
        assert_eq!(task["schedule"]["intervalHours"], 2);
        assert_eq!(task["schedule"]["days"], json!(["MO", "WE"]));
    }
}
