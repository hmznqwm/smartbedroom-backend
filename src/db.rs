use chrono::{DateTime, Duration, Utc};
use chrono_tz::Asia::Jakarta;
use sqlx::{sqlite::SqlitePoolOptions, Row, SqlitePool};

use crate::models::{
    build_gsheet_row, compute_measurements, GsheetRowPayload, SleepHistoryRecordDto,
    SleepMeasurementsDto, TelemetryPayload,
};

#[derive(Clone)]
pub struct AppDb {
    pool: SqlitePool,
}

impl AppDb {
    pub async fn connect(database_url: &str) -> Result<Self, sqlx::Error> {
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect(database_url)
            .await?;

        let db = Self { pool };
        db.init_schema().await?;
        Ok(db)
    }

    async fn init_schema(&self) -> Result<(), sqlx::Error> {
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS latest_telemetry (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                payload_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS sleep_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL,
                date_str TEXT NOT NULL,
                time_str TEXT NOT NULL,
                status TEXT NOT NULL,
                is_comfortable INTEGER NOT NULL,
                pir_count INTEGER NOT NULL,
                snore_count INTEGER NOT NULL,
                sound_level INTEGER,
                temp REAL NOT NULL,
                hum REAL NOT NULL,
                gas_raw INTEGER NOT NULL,
                fan_active INTEGER NOT NULL,
                lamp_active INTEGER NOT NULL,
                measurements_json TEXT NOT NULL,
                gsheet_row_json TEXT NOT NULL,
                gsheet_synced INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS command_queue (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                action TEXT NOT NULL,
                created_at TEXT NOT NULL,
                acked INTEGER NOT NULL DEFAULT 0
            );
            "#,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn save_latest_telemetry(
        &self,
        payload: &TelemetryPayload,
        now_utc: DateTime<Utc>,
    ) -> Result<(), sqlx::Error> {
        let json_str = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
        let ts = now_utc.to_rfc3339();
        sqlx::query(
            r#"
            INSERT INTO latest_telemetry (id, payload_json, updated_at)
            VALUES (1, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                payload_json = excluded.payload_json,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(json_str)
        .bind(ts)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn get_latest_telemetry(
        &self,
        now_utc: DateTime<Utc>,
    ) -> Result<Option<(TelemetryPayload, DateTime<Utc>, bool)>, sqlx::Error> {
        let row = sqlx::query("SELECT payload_json, updated_at FROM latest_telemetry WHERE id = 1")
            .fetch_optional(&self.pool)
            .await?;

        let Some(row) = row else {
            return Ok(None);
        };
        let payload_json: String = row.try_get("payload_json")?;
        let updated_at_str: String = row.try_get("updated_at")?;

        let payload: TelemetryPayload =
            serde_json::from_str(&payload_json).unwrap_or_default();
        let updated_at = DateTime::parse_from_rfc3339(&updated_at_str)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or(now_utc);
        let online = (now_utc - updated_at) <= Duration::seconds(20);

        Ok(Some((payload, updated_at, online)))
    }

    /// Menyimpan baris riwayat bila:
    /// - status/kategori berubah, atau
    /// - sudah >= 10 menit sejak rekaman terakhir, atau
    /// - status bahaya aktif (cooldown 1 menit agar tidak spam tiap 3 detik).
    pub async fn maybe_record_history(
        &self,
        payload: &TelemetryPayload,
        now_utc: DateTime<Utc>,
    ) -> Result<Option<i64>, sqlx::Error> {
        if !payload.valid || payload.preheating {
            return Ok(None);
        }

        let measurements = compute_measurements(payload);
        let last_row = sqlx::query(
            "SELECT timestamp, status FROM sleep_history ORDER BY id DESC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;

        let should_insert = match last_row {
            None => true,
            Some(row) => {
                let last_status: String = row.try_get("status")?;
                let last_ts_str: String = row.try_get("timestamp")?;
                let last_ts = DateTime::parse_from_rfc3339(&last_ts_str)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or(now_utc - Duration::minutes(11));

                let min_gap = if payload.danger {
                    Duration::minutes(1)
                } else {
                    Duration::minutes(10)
                };
                last_status != measurements.category || (now_utc - last_ts) >= min_gap
            }
        };

        if !should_insert {
            return Ok(None);
        }

        let wib = now_utc.with_timezone(&Jakarta);
        let date_str = wib.format("%Y-%m-%d").to_string();
        let time_str = wib.format("%H:%M:%S").to_string();
        let is_comfortable = measurements.score.map(|s| s >= 60.0).unwrap_or(false);
        let measurements_json = serde_json::to_string(&measurements).unwrap_or_default();
        let gsheet_row = build_gsheet_row(payload, now_utc);
        let gsheet_row_json = serde_json::to_string(&gsheet_row).unwrap_or_default();
        let sound_level = if payload.sound_raw > 0 {
            Some(payload.sound_raw)
        } else {
            Some(payload.sound)
        };

        let res = sqlx::query(
            r#"
            INSERT INTO sleep_history (
                timestamp, date_str, time_str, status, is_comfortable,
                pir_count, snore_count, sound_level, temp, hum, gas_raw,
                fan_active, lamp_active, measurements_json, gsheet_row_json, gsheet_synced
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0)
            "#,
        )
        .bind(wib.to_rfc3339())
        .bind(date_str)
        .bind(time_str)
        .bind(measurements.category)
        .bind(if is_comfortable { 1 } else { 0 })
        .bind(payload.pir_count)
        .bind(0_i64)
        .bind(sound_level)
        .bind(payload.temp)
        .bind(payload.hum)
        .bind(if payload.gas_raw > 0 {
            payload.gas_raw
        } else {
            payload.gas
        })
        .bind(if payload.relay { 1 } else { 0 })
        .bind(if payload.lamp { 1 } else { 0 })
        .bind(measurements_json)
        .bind(gsheet_row_json)
        .execute(&self.pool)
        .await?;

        Ok(Some(res.last_insert_rowid()))
    }

    pub async fn list_history(&self, limit: i64) -> Result<Vec<SleepHistoryRecordDto>, sqlx::Error> {
        let clamped = limit.clamp(1, 500);
        let rows = sqlx::query(
            r#"
            SELECT id, timestamp, date_str, time_str, status, is_comfortable,
                   pir_count, snore_count, sound_level, temp, hum, gas_raw,
                   fan_active, lamp_active, measurements_json, gsheet_synced
            FROM sleep_history
            ORDER BY id DESC
            LIMIT ?
            "#,
        )
        .bind(clamped)
        .fetch_all(&self.pool)
        .await?;

        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let measurements_json: String = row.try_get("measurements_json")?;
            let measurements: SleepMeasurementsDto =
                serde_json::from_str(&measurements_json).unwrap_or(SleepMeasurementsDto {
                    motion_per_min: 0,
                    sound_dba: 0.0,
                    temp: 0.0,
                    hum: 0.0,
                    gas_ppm: 0.0,
                    preheating: false,
                    score: None,
                    category: "-".to_string(),
                });

            let sound_level: Option<i64> = row.try_get("sound_level")?;
            records.push(SleepHistoryRecordDto {
                id: row.try_get("id")?,
                timestamp: row.try_get("timestamp")?,
                date_str: row.try_get("date_str")?,
                time_str: row.try_get("time_str")?,
                status: row.try_get("status")?,
                is_comfortable: row.try_get::<i64, _>("is_comfortable")? == 1,
                pir_count: row.try_get("pir_count")?,
                snore_count: row.try_get("snore_count")?,
                sound_level: sound_level.filter(|s| *s >= 0),
                temp: row.try_get("temp")?,
                hum: row.try_get("hum")?,
                gas_raw: row.try_get("gas_raw")?,
                fan_active: row.try_get::<i64, _>("fan_active")? == 1,
                lamp_active: row.try_get::<i64, _>("lamp_active")? == 1,
                measurements,
                gsheet_synced: row.try_get::<i64, _>("gsheet_synced")? == 1,
            });
        }

        Ok(records)
    }

    pub async fn clear_history(&self) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM sleep_history")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn pending_gsheet_rows(
        &self,
        limit: i64,
    ) -> Result<Vec<(i64, GsheetRowPayload)>, sqlx::Error> {
        let rows = sqlx::query(
            "SELECT id, gsheet_row_json FROM sleep_history WHERE gsheet_synced = 0 ORDER BY id ASC LIMIT ?",
        )
        .bind(limit.clamp(1, 50))
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::new();
        for row in rows {
            let id: i64 = row.try_get("id")?;
            let json_str: String = row.try_get("gsheet_row_json")?;
            if let Ok(parsed) = serde_json::from_str::<GsheetRowPayload>(&json_str) {
                out.push((id, parsed));
            }
        }
        Ok(out)
    }

    pub async fn mark_gsheet_synced(&self, id: i64) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE sleep_history SET gsheet_synced = 1 WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn enqueue_command(
        &self,
        action: &str,
        now_utc: DateTime<Utc>,
    ) -> Result<i64, sqlx::Error> {
        let res = sqlx::query("INSERT INTO command_queue (action, created_at, acked) VALUES (?, ?, 0)")
            .bind(action.trim())
            .bind(now_utc.to_rfc3339())
            .execute(&self.pool)
            .await?;
        Ok(res.last_insert_rowid())
    }

    pub async fn pop_pending_commands(&self, limit: i64) -> Result<Vec<String>, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query(
            "SELECT id, action FROM command_queue WHERE acked = 0 ORDER BY id ASC LIMIT ?",
        )
        .bind(limit.clamp(1, 20))
        .fetch_all(&mut *tx)
        .await?;

        let mut actions = Vec::with_capacity(rows.len());
        for row in rows {
            let id: i64 = row.try_get("id")?;
            let action: String = row.try_get("action")?;
            sqlx::query("UPDATE command_queue SET acked = 1 WHERE id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            actions.push(action);
        }
        tx.commit().await?;
        Ok(actions)
    }
}
