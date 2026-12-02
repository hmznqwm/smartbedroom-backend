use chrono::{DateTime, Utc};
use chrono_tz::Asia::Jakarta;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryPayload {
    #[serde(default)]
    pub valid: bool,
    #[serde(default)]
    pub wifi_ssid: String,
    #[serde(default)]
    pub wifi_ip: String,
    #[serde(default)]
    pub relay: bool,
    #[serde(default, rename = "auto")]
    pub auto_mode: bool,
    #[serde(default)]
    pub lamp: bool,
    #[serde(default)]
    pub buzzer: bool,
    #[serde(default)]
    pub danger: bool,
    #[serde(default)]
    pub danger_reason: String,
    #[serde(default)]
    pub smoke_hazard: bool,
    #[serde(default)]
    pub alarm_enabled: bool,
    #[serde(default = "default_alarm_hour")]
    pub alarm_hour: i64,
    #[serde(default)]
    pub alarm_min: i64,
    #[serde(default)]
    pub alarm_ringing: bool,
    #[serde(default)]
    pub clock_synced: bool,
    #[serde(default)]
    pub esp_hour: Option<i64>,
    #[serde(default)]
    pub esp_min: Option<i64>,
    #[serde(default)]
    pub dht_ok: bool,
    #[serde(default)]
    pub temp: f64,
    #[serde(default)]
    pub hum: f64,
    #[serde(default)]
    pub pir_raw: i64,
    #[serde(default)]
    pub pir_warmed: bool,
    #[serde(default)]
    pub pir_warmup_left: i64,
    #[serde(default)]
    pub pir_count: i64,
    #[serde(default)]
    pub motion_per_min: i64,
    #[serde(default)]
    pub sound: i64,
    #[serde(default)]
    pub sound_raw: i64,
    #[serde(default)]
    pub sound_dba: f64,
    #[serde(default)]
    pub gas: i64,
    #[serde(default)]
    pub gas_raw: i64,
    #[serde(default)]
    pub gas_ppm: f64,
    #[serde(default)]
    pub preheating: bool,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

fn default_alarm_hour() -> i64 {
    6
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SleepMeasurementsDto {
    pub motion_per_min: i64,
    pub sound_dba: f64,
    pub temp: f64,
    pub hum: f64,
    pub gas_ppm: f64,
    pub preheating: bool,
    pub score: Option<f64>,
    pub category: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SleepHistoryRecordDto {
    pub id: i64,
    pub timestamp: String,
    pub date_str: String,
    pub time_str: String,
    pub status: String,
    pub is_comfortable: bool,
    pub pir_count: i64,
    pub snore_count: i64,
    pub sound_level: Option<i64>,
    pub temp: f64,
    pub hum: f64,
    pub gas_raw: i64,
    pub fan_active: bool,
    pub lamp_active: bool,
    pub measurements: SleepMeasurementsDto,
    pub gsheet_synced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GsheetRowPayload {
    pub date: String,
    pub time: String,
    pub temp: String,
    pub hum: String,
    pub motion: i64,
    pub pir_total: i64,
    pub sound_dba: String,
    pub gas_ppm: String,
    pub score: String,
    pub category: String,
    pub fan: String,
    pub fan_mode: String,
    pub lamp: String,
    pub buzzer: String,
    pub note: String,
}

#[derive(Debug, Deserialize)]
pub struct EnqueueCommandRequest {
    pub action: String,
}

/// Menghitung Indeks Prototipe identik dengan `SmartBedroom.ino` & `SleepMeasurements`.
pub fn compute_measurements(t: &TelemetryPayload) -> SleepMeasurementsDto {
    if !t.valid || t.preheating {
        return SleepMeasurementsDto {
            motion_per_min: t.motion_per_min,
            sound_dba: t.sound_dba,
            temp: t.temp,
            hum: t.hum,
            gas_ppm: t.gas_ppm,
            preheating: t.preheating,
            score: None,
            category: "Pre-heating MQ-135".to_string(),
        };
    }

    let motion_score = if t.motion_per_min == 0 {
        100.0
    } else if t.motion_per_min <= 2 {
        70.0
    } else {
        30.0
    };

    let sound_score = if t.sound_dba < 30.0 {
        100.0
    } else if t.sound_dba <= 40.0 {
        65.0
    } else {
        25.0
    };

    let temp_score = if (18.0..=25.8).contains(&t.temp) {
        100.0
    } else if (16.0..18.0).contains(&t.temp) || (t.temp > 25.8 && t.temp <= 27.0) {
        65.0
    } else {
        25.0
    };

    let hum_score = if (30.0..=50.0).contains(&t.hum) {
        100.0
    } else if t.hum > 50.0 && t.hum <= 60.0 {
        75.0
    } else {
        25.0
    };

    let gas_score = if t.gas_ppm <= 100.0 {
        100.0
    } else if t.gas_ppm <= 300.0 {
        60.0
    } else {
        20.0
    };

    let raw_total: f64 = 0.45 * motion_score
        + 0.20 * sound_score
        + 0.15 * temp_score
        + 0.10 * hum_score
        + 0.10 * gas_score;
    let total = (raw_total * 100.0).round() / 100.0;

    let category = if total >= 80.0 {
        "Indeks tinggi"
    } else if total >= 60.0 {
        "Indeks sedang"
    } else {
        "Indeks rendah"
    };

    SleepMeasurementsDto {
        motion_per_min: t.motion_per_min,
        sound_dba: t.sound_dba,
        temp: t.temp,
        hum: t.hum,
        gas_ppm: t.gas_ppm,
        preheating: false,
        score: Some(total),
        category: category.to_string(),
    }
}

pub fn build_gsheet_row(t: &TelemetryPayload, now_utc: DateTime<Utc>) -> GsheetRowPayload {
    let wib = now_utc.with_timezone(&Jakarta);
    let m = compute_measurements(t);

    let mut notes = Vec::new();
    if t.danger && !t.danger_reason.trim().is_empty() {
        notes.push(format!("BAHAYA: {}", t.danger_reason.trim()));
    } else if t.danger {
        notes.push("BAHAYA".to_string());
    }
    if t.preheating {
        notes.push("Pre-heating MQ-135".to_string());
    }
    if !t.pir_warmed {
        notes.push("Warm-up PIR".to_string());
    }
    if !t.dht_ok {
        notes.push("DHT22 ERR".to_string());
    }
    let note = if notes.is_empty() {
        "Normal".to_string()
    } else {
        notes.join("; ")
    };

    GsheetRowPayload {
        date: wib.format("%Y-%m-%d").to_string(),
        time: wib.format("%H:%M:%S").to_string(),
        temp: if t.dht_ok {
            format!("{:.1}", t.temp)
        } else {
            String::new()
        },
        hum: if t.dht_ok {
            format!("{:.1}", t.hum)
        } else {
            String::new()
        },
        motion: t.motion_per_min,
        pir_total: t.pir_count,
        sound_dba: format!("{:.1}", t.sound_dba),
        gas_ppm: format!("{:.1}", t.gas_ppm),
        score: m.score.map(|s| format!("{s:.2}")).unwrap_or_default(),
        category: m.category,
        fan: if t.relay { "ON" } else { "OFF" }.to_string(),
        fan_mode: if t.auto_mode { "Otomatis" } else { "Manual" }.to_string(),
        lamp: if t.lamp { "ON" } else { "OFF" }.to_string(),
        buzzer: if t.buzzer { "ON" } else { "OFF" }.to_string(),
        note,
    }
}

pub fn is_allowed_command(action: &str) -> bool {
    let trimmed = action.trim();
    const ALLOWED_PREFIXES: &[&str] = &[
        "/on",
        "/off",
        "/auto",
        "/manual",
        "/lamp_on",
        "/lamp_off",
        "/lamp_blink",
        "/alarm_set",
        "/alarm_stop",
        "/time_sync",
        "/buzz_test",
        "/pir_reset",
    ];
    ALLOWED_PREFIXES
        .iter()
        .any(|prefix| trimmed == *prefix || trimmed.starts_with(&format!("{prefix}?")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prototype_score_matches_ideal_conditions() {
        let payload = TelemetryPayload {
            valid: true,
            dht_ok: true,
            temp: 24.0,
            hum: 45.0,
            motion_per_min: 0,
            sound_dba: 26.0,
            gas_ppm: 40.0,
            preheating: false,
            ..Default::default()
        };
        let m = compute_measurements(&payload);
        assert_eq!(m.score, Some(100.0));
        assert_eq!(m.category, "Indeks tinggi");
    }

    #[test]
    fn command_allowlist_blocks_arbitrary_paths() {
        assert!(is_allowed_command("/on"));
        assert!(is_allowed_command("/alarm_set?hour=6&min=30&en=1"));
        assert!(!is_allowed_command("/wifi_reset"));
        assert!(!is_allowed_command("/update"));
    }
}

impl Default for TelemetryPayload {
    fn default() -> Self {
        Self {
            valid: false,
            wifi_ssid: String::new(),
            wifi_ip: String::new(),
            relay: false,
            auto_mode: false,
            lamp: false,
            buzzer: false,
            danger: false,
            danger_reason: String::new(),
            smoke_hazard: false,
            alarm_enabled: false,
            alarm_hour: 6,
            alarm_min: 0,
            alarm_ringing: false,
            clock_synced: false,
            esp_hour: None,
            esp_min: None,
            dht_ok: false,
            temp: 0.0,
            hum: 0.0,
            pir_raw: 0,
            pir_warmed: true,
            pir_warmup_left: 0,
            pir_count: 0,
            motion_per_min: 0,
            sound: 0,
            sound_raw: 0,
            sound_dba: 0.0,
            gas: 0,
            gas_raw: 0,
            gas_ppm: 0.0,
            preheating: false,
            extra: serde_json::Map::new(),
        }
    }
}
