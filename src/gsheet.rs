use chrono::Utc;
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::models::GsheetRowPayload;

#[derive(Clone)]
pub enum GsheetSinkConfig {
    Disabled,
    AppsScriptWebhook {
        webhook_url: String,
    },
    ServiceAccount {
        spreadsheet_id: String,
        sheet_tab: String,
        client_email: String,
        private_key_pem: String,
    },
}

#[derive(Deserialize)]
struct ServiceAccountKeyFile {
    client_email: String,
    private_key: String,
}

#[derive(Serialize)]
struct JwtClaims<'a> {
    iss: &'a str,
    scope: &'a str,
    aud: &'a str,
    exp: usize,
    iat: usize,
}

#[derive(Deserialize)]
struct OAuthTokenResponse {
    access_token: String,
}

impl GsheetSinkConfig {
    pub fn from_env() -> Self {
        if let (Ok(sa_json), Ok(sheet_id)) = (
            std::env::var("GOOGLE_SERVICE_ACCOUNT_JSON"),
            std::env::var("GOOGLE_SHEET_ID"),
        ) {
            let trimmed_json = sa_json.trim();
            let trimmed_id = sheet_id.trim();
            if !trimmed_json.is_empty() && !trimmed_id.is_empty() {
                if let Ok(parsed) = serde_json::from_str::<ServiceAccountKeyFile>(trimmed_json) {
                    let tab = std::env::var("GOOGLE_SHEET_TAB")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "Data Sensor".to_string());
                    return Self::ServiceAccount {
                        spreadsheet_id: trimmed_id.to_string(),
                        sheet_tab: tab,
                        client_email: parsed.client_email,
                        private_key_pem: parsed.private_key,
                    };
                }
            }
        }

        if let Ok(url) = std::env::var("GSHEET_WEBHOOK_URL") {
            let cleaned = url.trim();
            if !cleaned.is_empty() {
                return Self::AppsScriptWebhook {
                    webhook_url: cleaned.to_string(),
                };
            }
        }

        Self::Disabled
    }

    pub fn mode_name(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::AppsScriptWebhook { .. } => "apps_script_webhook",
            Self::ServiceAccount { .. } => "google_sheets_api_v4",
        }
    }
}

pub async fn push_row_to_google_sheet(
    client: &reqwest::Client,
    config: &GsheetSinkConfig,
    row: &GsheetRowPayload,
) -> Result<(), String> {
    match config {
        GsheetSinkConfig::Disabled => Ok(()),
        GsheetSinkConfig::AppsScriptWebhook { webhook_url } => {
            let resp = client
                .post(webhook_url)
                .json(row)
                .send()
                .await
                .map_err(|e| format!("Webhook request error: {e}"))?;

            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                return Err(format!("Webhook HTTP {status}: {body}"));
            }
            if body.contains("\"ok\":false") {
                return Err(format!("Apps Script error: {body}"));
            }
            Ok(())
        }
        GsheetSinkConfig::ServiceAccount {
            spreadsheet_id,
            sheet_tab,
            client_email,
            private_key_pem,
        } => {
            let now = Utc::now().timestamp() as usize;
            let claims = JwtClaims {
                iss: client_email,
                scope: "https://www.googleapis.com/auth/spreadsheets",
                aud: "https://oauth2.googleapis.com/token",
                iat: now,
                exp: now + 3500,
            };
            let key = EncodingKey::from_rsa_pem(private_key_pem.as_bytes())
                .map_err(|e| format!("Invalid RSA private key: {e}"))?;
            let jwt = encode(&Header::new(Algorithm::RS256), &claims, &key)
                .map_err(|e| format!("JWT sign error: {e}"))?;

            let token_resp = client
                .post("https://oauth2.googleapis.com/token")
                .form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                    ("assertion", jwt.as_str()),
                ])
                .send()
                .await
                .map_err(|e| format!("OAuth token request error: {e}"))?;

            if !token_resp.status().is_success() {
                let err_body = token_resp.text().await.unwrap_or_default();
                return Err(format!("OAuth error: {err_body}"));
            }
            let token: OAuthTokenResponse = token_resp
                .json()
                .await
                .map_err(|e| format!("OAuth parse error: {e}"))?;

            let append_url = format!(
                "https://sheets.googleapis.com/v4/spreadsheets/{spreadsheet_id}/values/{sheet_tab}!A:O:append?valueInputOption=USER_ENTERED"
            );
            let body = json!({
                "values": [[
                    row.date,
                    row.time,
                    row.temp,
                    row.hum,
                    row.motion,
                    row.pir_total,
                    row.sound_dba,
                    row.gas_ppm,
                    row.score,
                    row.category,
                    row.fan,
                    row.fan_mode,
                    row.lamp,
                    row.buzzer,
                    row.note
                ]]
            });

            let append_resp = client
                .post(&append_url)
                .bearer_auth(&token.access_token)
                .json(&body)
                .send()
                .await
                .map_err(|e| format!("Sheets append error: {e}"))?;

            if !append_resp.status().is_success() {
                let err_body = append_resp.text().await.unwrap_or_default();
                return Err(format!("Sheets API error: {err_body}"));
            }
            Ok(())
        }
    }
}
