//! Системные мелочи: имя ПК, свободное место, запрет сна, интеграция с проводником.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, OnceLock},
};

pub fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "Kometa".into())
}

/// Свободное место на диске, где лежит `path`.
pub fn free_space(path: &Path) -> Option<u64> {
    use sysinfo::Disks;
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = canon.to_string_lossy().to_string();
    let p = PathBuf::from(s.trim_start_matches(r"\\?\"));
    let disks = Disks::new_with_refreshed_list();
    disks
        .iter()
        .filter(|d| p.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| d.available_space())
}

// ---------- запрет сна на время передачи ----------

type AwakeState = Arc<(Mutex<usize>, Condvar)>;
static AWAKE: OnceLock<AwakeState> = OnceLock::new();

fn awake() -> &'static AwakeState {
    AWAKE.get_or_init(|| {
        let state: AwakeState = Arc::new((Mutex::new(0usize), Condvar::new()));
        let worker = state.clone();
        std::thread::spawn(move || {
            let (m, c) = &*worker;
            let mut g = m.lock().unwrap();
            loop {
                while *g == 0 {
                    set_awake(false);
                    g = c.wait(g).unwrap();
                }
                set_awake(true);
                while *g > 0 {
                    g = c.wait(g).unwrap();
                }
            }
        });
        state
    })
}

#[cfg(windows)]
fn set_awake(on: bool) {
    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
    };
    unsafe {
        if on {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        } else {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}
#[cfg(not(windows))]
fn set_awake(_on: bool) {}

/// Пока жив этот объект, Windows не уходит в сон.
pub struct AwakeGuard;

impl AwakeGuard {
    pub fn new() -> Self {
        let (m, c) = &**awake();
        *m.lock().unwrap() += 1;
        c.notify_all();
        AwakeGuard
    }
}

impl Drop for AwakeGuard {
    fn drop(&mut self) {
        let (m, c) = &**awake();
        let mut g = m.lock().unwrap();
        *g = g.saturating_sub(1);
        c.notify_all();
    }
}

// ---------- проводник и ссылки kometa:// ----------

#[cfg(windows)]
pub fn shell_install(exe: &str) -> anyhow::Result<()> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for base in [
        r"Software\Classes\*\shell\Kometa",
        r"Software\Classes\Directory\shell\Kometa",
    ] {
        let (k, _) = hkcu.create_subkey(base)?;
        k.set_value("", &"Отправить через Kometa")?;
        k.set_value("Icon", &format!("\"{exe}\""))?;
        let (c, _) = hkcu.create_subkey(format!(r"{base}\command"))?;
        c.set_value("", &format!("\"{exe}\" \"%1\""))?;
    }
    let (k, _) = hkcu.create_subkey(r"Software\Classes\kometa")?;
    k.set_value("", &"URL:Kometa")?;
    k.set_value("URL Protocol", &"")?;
    let (c, _) = hkcu.create_subkey(r"Software\Classes\kometa\shell\open\command")?;
    c.set_value("", &format!("\"{exe}\" \"%1\""))?;
    Ok(())
}

#[cfg(windows)]
pub fn shell_remove() -> anyhow::Result<()> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for base in [
        r"Software\Classes\*\shell\Kometa",
        r"Software\Classes\Directory\shell\Kometa",
        r"Software\Classes\kometa",
    ] {
        let _ = hkcu.delete_subkey_all(base);
    }
    Ok(())
}

#[cfg(windows)]
pub fn shell_installed() -> bool {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Classes\kometa")
        .is_ok()
}

#[cfg(not(windows))]
pub fn shell_install(_exe: &str) -> anyhow::Result<()> {
    Err(anyhow::anyhow!("Доступно только в Windows"))
}
#[cfg(not(windows))]
pub fn shell_remove() -> anyhow::Result<()> {
    Ok(())
}
#[cfg(not(windows))]
pub fn shell_installed() -> bool {
    false
}

pub fn reveal(path: &str) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer")
            .arg(format!("/select,{}", path.replace('/', "\\")))
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}
