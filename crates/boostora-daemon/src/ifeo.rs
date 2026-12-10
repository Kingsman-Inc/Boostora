//! Prioridade do jogo via registo do Windows (Image File Execution Options → PerfOptions).
//!
//! O próprio Windows aplica a prioridade quando o jogo arranca, por isso o Boostora não precisa
//! de abrir o processo do jogo (relevante com anti-cheat). Requer Administrador (HKLM) e só tem
//! efeito no próximo arranque do jogo. As entradas criadas ficam registadas num ficheiro e são
//! removidas pelo "Full Rollback".

use boostora_common::profile::ProcessPrioritySetting;
use std::fs;
use std::path::PathBuf;

const IFEO: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";

pub fn priority_value(p: ProcessPrioritySetting) -> Option<u32> {
    match p {
        ProcessPrioritySetting::High => Some(3),
        ProcessPrioritySetting::AboveNormal => Some(6),
        ProcessPrioritySetting::Normal => None,
    }
}

pub struct IfeoStore {
    path: PathBuf,
}

impl IfeoStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn load(&self) -> Vec<String> {
        fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self, v: &[String]) {
        if let Ok(j) = serde_json::to_string_pretty(v) {
            let _ = fs::write(&self.path, j);
        }
    }

    /// Define `CpuPriorityClass` para o executável. Devolve `false` sem permissões.
    pub fn apply(&self, exe: &str, prio: ProcessPrioritySetting) -> bool {
        let Some(val) = priority_value(prio) else { return false };
        if !valid_exe_name(exe) || !set_value(exe, val) {
            return false;
        }
        let mut v = self.load();
        if !v.iter().any(|e| e.eq_ignore_ascii_case(exe)) {
            v.push(exe.to_string());
            self.save(&v);
        }
        true
    }

    /// Remove todas as entradas que o Boostora criou. Devolve quantas.
    pub fn clear_all(&self) -> usize {
        let v = self.load();
        let mut kept = Vec::new();
        let mut removed = 0;
        for e in v {
            if remove_value(&e) {
                removed += 1;
            } else {
                kept.push(e);
            }
        }
        self.save(&kept);
        removed
    }
}

/// Só nomes simples de ficheiro (sem caminhos nem caracteres de registo).
pub fn valid_exe_name(n: &str) -> bool {
    n.to_ascii_lowercase().ends_with(".exe")
        && n.len() < 100
        && !n.contains(['\\', '/', '\0'])
        && n.chars().all(|c| c.is_ascii_alphanumeric() || " ._-()".contains(c))
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn set_value(exe: &str, val: u32) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_SET_VALUE,
        REG_DWORD, REG_OPTION_NON_VOLATILE,
    };
    let sub = wide(&format!(r"{IFEO}\{exe}\PerfOptions"));
    let name = wide("CpuPriorityClass");
    let mut key = HKEY::default();
    unsafe {
        if RegCreateKeyExW(
            HKEY_LOCAL_MACHINE, PCWSTR(sub.as_ptr()), 0, PCWSTR::null(),
            REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None,
        )
        .is_err()
        {
            return false;
        }
        let ok = RegSetValueExW(key, PCWSTR(name.as_ptr()), 0, REG_DWORD, Some(&val.to_le_bytes())).is_ok();
        let _ = RegCloseKey(key);
        ok
    }
}

#[cfg(windows)]
fn remove_value(exe: &str) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{RegDeleteTreeW, HKEY_LOCAL_MACHINE};
    // Só apaga a subchave PerfOptions; a chave do executável fica (pode ter valores de terceiros).
    let sub = wide(&format!(r"{IFEO}\{exe}\PerfOptions"));
    let r = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(sub.as_ptr())) };
    r.is_ok() || r == ERROR_FILE_NOT_FOUND
}

#[cfg(not(windows))]
fn set_value(_: &str, _: u32) -> bool { false }
#[cfg(not(windows))]
fn remove_value(_: &str) -> bool { true }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exe_name_validation() {
        assert!(valid_exe_name("game.exe"));
        assert!(valid_exe_name("My Game (x64).exe"));
        assert!(!valid_exe_name(r"..\evil.exe"));
        assert!(!valid_exe_name("a/b.exe"));
        assert!(!valid_exe_name("game.dll"));
    }

    #[test]
    fn priority_values() {
        assert_eq!(priority_value(ProcessPrioritySetting::High), Some(3));
        assert_eq!(priority_value(ProcessPrioritySetting::AboveNormal), Some(6));
        assert_eq!(priority_value(ProcessPrioritySetting::Normal), None);
    }
}
