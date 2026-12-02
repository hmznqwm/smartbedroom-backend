# SmartBedroom Cloud Backend (Rust)

Backend online berbasis **Axum + SQLite + Reqwest** untuk:
1. Menerima telemetri berkala dari ESP32 (`POST /api/telemetry`) dan mengirim antrean perintah kontrol jarak jauh (`commands`) dalam respons JSON yang sama.
2. Menyimpan status terbaru (`GET /api/telemetry/latest`) dan rekapan **Riwayat Deteksi Tidur** terpusat 24 jam (`GET /api/history`, `DELETE /api/history`).
3. Menyinkronkan baris rekapan ke **Google Sheets** secara otomatis tiap 60 detik (atau langsung saat ada status baru/bahaya), mendukung:
   - **Opsi A (Tercepat):** URL Web App Google Apps Script (`/exec`) via `GSHEET_WEBHOOK_URL`
   - **Opsi B (Resmi Google Sheets API v4):** Service Account JSON via `GOOGLE_SERVICE_ACCOUNT_JSON` + `GOOGLE_SHEET_ID`

## Menjalankan Secara Lokal
```powershell
$env:PORT = "8080"
$env:GSHEET_WEBHOOK_URL = "https://script.google.com/macros/s/.../exec"
cargo run
```

## Deploy Online (Railway / Render / Fly.io / VPS)
Proyek ini sudah menyertakan [Dockerfile](Dockerfile), jadi platform cloud bisa membangun binary Rust langsung di server tanpa perlu Docker lokal:
1. Upload/push folder `backend-rust` ke GitHub (atau deploy langsung via Railway/Render/Fly CLI).
2. Pasang persistent volume/disk di `/data` agar `smartbedroom.db` tidak terhapus saat container restart, dengan env var:
   - `DATABASE_URL=sqlite:///data/smartbedroom.db?mode=rwc`
   - `GSHEET_WEBHOOK_URL=<URL /exec Apps Script>` *(atau pakai `GOOGLE_SERVICE_ACCOUNT_JSON` + `GOOGLE_SHEET_ID`)*
   - Opsional: `API_KEY=<kunci_rahasia>`
3. Setelah server online dan mendapat domain HTTPS (misal `https://smartbedroom.up.railway.app`):
   - **ESP32**: buka `http://<IP_ESP32>/cloud` lalu masukkan URL backend Rust tersebut (atau isi `DEFAULT_CLOUD_URL` di `SmartBedroom.ino`).
   - **Flutter APK**: build dengan:
     ```powershell
     flutter build apk --split-per-abi --dart-define=CLOUD_API_URL=https://smartbedroom.up.railway.app
     ```
