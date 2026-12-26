use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tdm_engine::{TorrentEngineConfig, default_public_trackers};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Obsidian,
    Oled,
    Light,
}

fn default_true() -> bool {
    true
}

fn default_rpc_port() -> u16 {
    6800
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    pub default_output_dir: PathBuf,
    pub max_connections: u16,
    pub speed_limit_kbps: Option<u64>,
    pub proxy: String,
    pub ffmpeg_path: String,
    pub clipboard_watch: bool,
    pub extension_id: String,
    #[serde(default)]
    pub theme_mode: ThemeMode,

    // BitTorrent & P2P acceleration settings (qBittorrent Enhanced / LocalSend-style defaults)
    #[serde(default = "default_true")]
    pub bt_enable_dht: bool,
    #[serde(default = "default_true")]
    pub bt_enable_lsd: bool,
    #[serde(default = "default_true")]
    pub bt_enable_upnp: bool,
    #[serde(default)]
    pub bt_socks_proxy: String,
    #[serde(default)]
    pub bt_upload_limit_kbps: Option<u64>,
    #[serde(default)]
    pub bt_blocklist_url: String,
    #[serde(default = "default_true")]
    pub bt_auto_trackers: bool,
    #[serde(default = "default_public_trackers")]
    pub bt_extra_trackers: Vec<String>,

    // Aria2-compatible local JSON-RPC server (TDM-RS extension cloud bridge & standard Aria2 RPC clients)
    #[serde(default = "default_true")]
    pub rpc_enabled: bool,
    #[serde(default = "default_rpc_port")]
    pub rpc_port: u16,
    #[serde(default)]
    pub rpc_secret: String,

    // Optional Instagram session Cookie (auto-synced from TDM-RS browser extension or manually entered)
    #[serde(default)]
    pub instagram_cookie: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        let default_output_dir = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            default_output_dir,
            max_connections: 16,
            speed_limit_kbps: None,
            proxy: String::new(),
            ffmpeg_path: String::new(),
            clipboard_watch: true,
            extension_id: String::new(),
            theme_mode: ThemeMode::Obsidian,
            bt_enable_dht: true,
            bt_enable_lsd: true,
            bt_enable_upnp: true,
            bt_socks_proxy: String::new(),
            bt_upload_limit_kbps: None,
            bt_blocklist_url: String::new(),
            bt_auto_trackers: true,
            bt_extra_trackers: default_public_trackers(),
            rpc_enabled: true,
            rpc_port: default_rpc_port(),
            rpc_secret: String::new(),
            instagram_cookie: String::new(),
        }
    }
}

impl AppSettings {
    pub fn config_dir() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("tdm-fast")
    }

    pub fn data_dir() -> PathBuf {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("tdm-fast")
    }

    pub fn db_path() -> PathBuf {
        Self::data_dir().join("state.redb")
    }

    pub fn bt_session_dir() -> PathBuf {
        Self::data_dir().join("bt-session")
    }

    pub fn settings_path() -> PathBuf {
        Self::config_dir().join("settings.json")
    }

    pub fn resolved_bt_socks_proxy(&self) -> Option<String> {
        let explicit = self.bt_socks_proxy.trim();
        if !explicit.is_empty() {
            return Some(explicit.to_string());
        }
        let fallback = self.proxy.trim();
        if fallback.starts_with("socks5://") || fallback.starts_with("socks5h://") {
            return Some(fallback.to_string());
        }
        None
    }

    pub fn to_torrent_config(&self) -> TorrentEngineConfig {
        let blocklist = self.bt_blocklist_url.trim();
        TorrentEngineConfig {
            default_output_dir: self.default_output_dir.clone(),
            persistence_dir: Self::bt_session_dir(),
            enable_dht: self.bt_enable_dht,
            enable_lsd: self.bt_enable_lsd,
            enable_upnp: self.bt_enable_upnp,
            socks_proxy: self.resolved_bt_socks_proxy(),
            blocklist_url: (!blocklist.is_empty()).then(|| blocklist.to_string()),
            download_limit_bps: self.speed_limit_kbps.map(|k| k.saturating_mul(1024)),
            upload_limit_bps: self.bt_upload_limit_kbps.map(|k| k.saturating_mul(1024)),
            auto_trackers: self.bt_auto_trackers,
            trackers: self.bt_extra_trackers.clone(),
            peer_limit: Some((self.max_connections as usize).max(32) * 2),
        }
    }

    pub fn load() -> Self {
        let path = Self::settings_path();
        let mut settings = if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(mut parsed) = serde_json::from_str::<Self>(&raw)
        {
            parsed.rpc_secret = unprotect_secret(&parsed.rpc_secret);
            parsed.instagram_cookie = unprotect_secret(&parsed.instagram_cookie);
            parsed
        } else {
            Self::default()
        };

        // Ensure every installation has a non-empty CSPRNG RPC secret to prevent unauthenticated localhost access.
        if settings.rpc_secret.trim().is_empty() {
            settings.rpc_secret = generate_rpc_secret();
            let _ = settings.save();
        }
        settings
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::settings_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut to_store = self.clone();
        to_store.rpc_secret = protect_secret(&to_store.rpc_secret)?;
        to_store.instagram_cookie = protect_secret(&to_store.instagram_cookie)?;

        let json = serde_json::to_string_pretty(&to_store).map_err(|e| e.to_string())?;
        atomic_write_string(&path, &json)
    }
}

const DPAPI_PREFIX: &str = "dpapi:v1:";

/// Generates a 32-character hex CSPRNG secret token (128 bits of entropy).
pub fn generate_rpc_secret() -> String {
    let mut bytes = [0u8; 16];
    fill_os_random(&mut bytes);
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(windows)]
fn fill_os_random(buf: &mut [u8]) {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    // SAFETY: `buf` is a valid mutable byte slice for the call duration.
    let ok = unsafe { BCryptGenRandom(None, buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.is_ok();
    if !ok {
        fallback_random(buf);
    }
}

#[cfg(not(windows))]
fn fill_os_random(buf: &mut [u8]) {
    fallback_random(buf);
}

fn fallback_random(buf: &mut [u8]) {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut i = 0usize;
    while i < buf.len() {
        let mut h = RandomState::new().build_hasher();
        h.write_usize(i);
        let chunk = h.finish().to_le_bytes();
        let take = (buf.len() - i).min(chunk.len());
        buf[i..i + take].copy_from_slice(&chunk[..take]);
        i += take;
    }
}

#[cfg(windows)]
fn protect_secret(plain: &str) -> Result<String, String> {
    if plain.is_empty() || plain.starts_with(DPAPI_PREFIX) {
        return Ok(plain.to_string());
    }
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };
    let mut input = plain.as_bytes().to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `in_blob` points to valid `input` bytes; `out_blob` is populated by DPAPI and freed with `LocalFree`.
    let res = unsafe {
        CryptProtectData(
            &in_blob,
            windows::core::PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if res.is_ok() && !out_blob.pbData.is_null() && out_blob.cbData > 0 {
        let enc_slice = unsafe {
            std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize)
        };
        let mut hex = String::with_capacity(DPAPI_PREFIX.len() + enc_slice.len() * 2);
        hex.push_str(DPAPI_PREFIX);
        for b in enc_slice {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02x}");
        }
        unsafe {
            let _ = LocalFree(Some(HLOCAL(out_blob.pbData as *mut core::ffi::c_void)));
        }
        return Ok(hex);
    }
    Err("Windows DPAPI CryptProtectData failed; refusing to persist secret in plaintext".to_string())
}

#[cfg(windows)]
fn unprotect_secret(stored: &str) -> String {
    let Some(hex_payload) = stored.strip_prefix(DPAPI_PREFIX) else {
        return stored.to_string();
    };
    let Some(mut cipher) = decode_hex(hex_payload) else {
        return String::new();
    };
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: cipher.len() as u32,
        pbData: cipher.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `in_blob` points to valid `cipher` bytes; `out_blob` is freed with `LocalFree`.
    let res = unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if res.is_ok() && !out_blob.pbData.is_null() {
        let plain_slice = unsafe {
            std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize)
        };
        let text = String::from_utf8_lossy(plain_slice).into_owned();
        unsafe {
            let _ = LocalFree(Some(HLOCAL(out_blob.pbData as *mut core::ffi::c_void)));
        }
        return text;
    }
    String::new()
}

#[cfg(not(windows))]
fn protect_secret(plain: &str) -> Result<String, String> {
    Ok(plain.to_string())
}

#[cfg(not(windows))]
fn unprotect_secret(stored: &str) -> String {
    stored.to_string()
}

#[cfg(windows)]
fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let hi = (chunk[0] as char).to_digit(16)?;
        let lo = (chunk[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn atomic_write_string(path: &std::path::Path, content: &str) -> Result<(), String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_extension(format!("json.{}.{seq}.tmp", std::process::id()));
    {
        let mut file = fs::File::create(&tmp_path).map_err(|e| e.to_string())?;
        file.write_all(content.as_bytes())
            .map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        use windows::core::PCWSTR;
        let src_w: Vec<u16> = tmp_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let dst_w: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            MoveFileExW(
                PCWSTR(src_w.as_ptr()),
                PCWSTR(dst_w.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    {
        fs::rename(&tmp_path, path).map_err(|e| e.to_string())?;
    }
    Ok(())
}
