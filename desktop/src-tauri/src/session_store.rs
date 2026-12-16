//! Encrypted persistent Bilibili session cookie storage and hidden file helpers.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use base64::Engine;
use bilibili_crawler_core::register_cookie_secrets;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
struct StoredSession {
    v: u8,
    alg: String,
    data: String,
}

#[cfg(windows)]
mod dpapi {
    use std::ffi::c_void;
    use std::ptr;

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;
    const ENTROPY: &[u8] = b"com.local.bilibilicrawler.bilibili-session.v1";

    #[repr(C)]
    struct CryptDataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            p_data_in: *const CryptDataBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const CryptDataBlob,
            pv_reserved: *const c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut CryptDataBlob,
        ) -> i32;

        fn CryptUnprotectData(
            p_data_in: *const CryptDataBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const CryptDataBlob,
            pv_reserved: *const c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut CryptDataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    pub fn protect(plaintext: &[u8]) -> Result<Vec<u8>, String> {
        let len = u32::try_from(plaintext.len()).map_err(|_| "cookie 过长".to_string())?;
        let data_in = CryptDataBlob {
            cb_data: len,
            pb_data: plaintext.as_ptr() as *mut u8,
        };
        let entropy = CryptDataBlob {
            cb_data: ENTROPY.len() as u32,
            pb_data: ENTROPY.as_ptr() as *mut u8,
        };
        let mut data_out = CryptDataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };

        let ok = unsafe {
            CryptProtectData(
                &data_in,
                ptr::null(),
                &entropy,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut data_out,
            )
        };
        if ok == 0 {
            return Err(format!("DPAPI 加密失败: {}", std::io::Error::last_os_error()));
        }

        let bytes = if data_out.pb_data.is_null() {
            Vec::new()
        } else {
            let slice = unsafe {
                std::slice::from_raw_parts(data_out.pb_data, data_out.cb_data as usize)
            };
            let copied = slice.to_vec();
            unsafe {
                LocalFree(data_out.pb_data.cast());
            }
            copied
        };
        Ok(bytes)
    }

    pub fn unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        let len = u32::try_from(ciphertext.len()).map_err(|_| "会话密文过长".to_string())?;
        let data_in = CryptDataBlob {
            cb_data: len,
            pb_data: ciphertext.as_ptr() as *mut u8,
        };
        let entropy = CryptDataBlob {
            cb_data: ENTROPY.len() as u32,
            pb_data: ENTROPY.as_ptr() as *mut u8,
        };
        let mut data_out = CryptDataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };

        let ok = unsafe {
            CryptUnprotectData(
                &data_in,
                ptr::null_mut(),
                &entropy,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut data_out,
            )
        };
        if ok == 0 {
            return Err(format!("DPAPI 解密失败: {}", std::io::Error::last_os_error()));
        }

        let bytes = if data_out.pb_data.is_null() {
            Vec::new()
        } else {
            let len = data_out.cb_data as usize;
            let copied = unsafe { std::slice::from_raw_parts(data_out.pb_data, len) }.to_vec();
            unsafe {
                ptr::write_bytes(data_out.pb_data, 0, len);
                LocalFree(data_out.pb_data.cast());
            }
            copied
        };
        Ok(bytes)
    }
}

#[cfg(windows)]
const EXPECTED_ALG: &str = "dpapi";
#[cfg(not(windows))]
const EXPECTED_ALG: &str = "plain";

fn encode_payload(cookie: &str) -> Result<Vec<u8>, String> {
    #[cfg(windows)]
    {
        dpapi::protect(cookie.as_bytes())
    }
    #[cfg(not(windows))]
    {
        Ok(cookie.as_bytes().to_vec())
    }
}

fn decode_payload(bytes: &[u8]) -> Result<String, String> {
    #[cfg(windows)]
    let raw = dpapi::unprotect(bytes)?;
    #[cfg(not(windows))]
    let raw = bytes.to_vec();
    String::from_utf8(raw).map_err(|err| format!("会话内容编码无效: {err}"))
}

/// Set `FILE_ATTRIBUTE_HIDDEN` on Windows while preserving all other attributes.
#[cfg(windows)]
pub fn hide_file(path: &Path) -> std::io::Result<()> {
    use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
    use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};

    let attributes = fs::metadata(path)?.file_attributes();
    if attributes & FILE_ATTRIBUTE_HIDDEN != 0 {
        return Ok(());
    }
    let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // Preserve the other file attributes without creating a console subprocess.
    if unsafe { SetFileAttributesW(wide_path.as_ptr(), attributes | FILE_ATTRIBUTE_HIDDEN) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// No-op on non-Windows platforms.
#[cfg(not(windows))]
pub fn hide_file(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Persist an authenticated Bilibili cookie string to disk using user-scoped DPAPI encryption on Windows.
pub fn save_bilibili_cookie(path: &Path, cookie: &str) -> Result<(), String> {
    let trimmed = cookie.trim();
    if trimmed.is_empty() {
        return clear_bilibili_cookie(path);
    }
    register_cookie_secrets(trimmed);

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("创建会话目录失败: {err}"))?;
    }

    let protected = encode_payload(trimmed)?;
    let stored = StoredSession {
        v: 1,
        alg: EXPECTED_ALG.to_string(),
        data: base64::engine::general_purpose::STANDARD.encode(protected),
    };
    let json = serde_json::to_string(&stored).map_err(|err| format!("序列化会话失败: {err}"))?;

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("bilibili.bin");
    let tmp_path = parent.join(format!("{file_name}.tmp.{}", std::process::id()));

    fs::write(&tmp_path, json.as_bytes()).map_err(|err| format!("写入临时会话文件失败: {err}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        if path.exists() {
            let _ = fs::remove_file(path);
            fs::rename(&tmp_path, path).map_err(|rename_err| {
                let _ = fs::remove_file(&tmp_path);
                format!("保存会话文件失败: {rename_err}")
            })?;
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("保存会话文件失败: {err}"));
        }
    }

    let _ = hide_file(path);
    Ok(())
}

/// Load a persisted Bilibili cookie from disk and register its sensitive cookie values with the global scrubber.
pub fn load_bilibili_cookie(path: &Path) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path).map_err(|err| format!("读取会话文件失败: {err}"))?;
    let stored: StoredSession =
        serde_json::from_str(&raw).map_err(|err| format!("解析会话文件失败: {err}"))?;
    if stored.v != 1 || stored.alg != EXPECTED_ALG {
        return Err("不支持的会话存储格式".to_string());
    }
    let cipher = base64::engine::general_purpose::STANDARD
        .decode(stored.data.trim())
        .map_err(|err| format!("会话解码失败: {err}"))?;
    let cookie = decode_payload(&cipher)?;
    let trimmed = cookie.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    register_cookie_secrets(trimmed);
    Ok(Some(trimmed.to_string()))
}

/// Remove the persisted Bilibili session file if it exists.
pub fn clear_bilibili_cookie(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("删除会话文件失败: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn bilibili_session_save_load_tamper_and_clear_roundtrip() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("session").join("bilibili.bin");
        assert_eq!(load_bilibili_cookie(&path).unwrap(), None);

        let cookie = "SESSDATA=canary_secret_value_abc123; bili_jct=jct_canary_456";
        save_bilibili_cookie(&path, cookie).unwrap();
        assert!(path.is_file());

        #[cfg(windows)]
        {
            let disk_text = fs::read_to_string(&path).unwrap();
            assert!(
                !disk_text.contains("canary_secret_value_abc123"),
                "DPAPI-stored file must never contain plaintext SESSDATA"
            );
        }

        let loaded = load_bilibili_cookie(&path).unwrap();
        assert_eq!(loaded.as_deref(), Some(cookie));

        // Corrupted payload must return Err rather than silently returning stale data.
        fs::write(&path, r#"{"v":1,"alg":"dpapi","data":"not-valid-base64!!!"}"#).unwrap();
        assert!(load_bilibili_cookie(&path).is_err());

        clear_bilibili_cookie(&path).unwrap();
        assert!(!path.exists());
        assert_eq!(load_bilibili_cookie(&path).unwrap(), None);
    }
}
