//! Congelar apps em segundo plano durante o jogo. Os processos que o utilizador escolheu (por
//! nome, ex.: chrome.exe) ficam suspensos (NtSuspendProcess): deixam de gastar CPU, rede e disco
//! mas mantêm tudo na memória e continuam de onde estavam quando o jogo fecha.
//!
//! Segurança: nunca suspende processos do sistema, o próprio jogo, anti-cheats nem o Boostora.
//! Os PIDs suspensos ficam em `frozen.json` (com a hora de criação do processo); se o daemon
//! fechar a meio, são retomados no arranque seguinte. Voice chat (Discord, TeamSpeak) NÃO deve
//! ser congelado: pararia o áudio.

use crate::process_manager::{list_running_processes, RunningProcess};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Nunca suspender (comparado em minúsculas).
const NEVER: &[&str] = &[
    "system", "registry", "smss.exe", "csrss.exe", "wininit.exe", "winlogon.exe", "services.exe", "lsass.exe",
    "svchost.exe", "dwm.exe", "explorer.exe", "fontdrvhost.exe", "audiodg.exe", "ctfmon.exe", "sihost.exe",
    "taskhostw.exe", "searchhost.exe", "startmenuexperiencehost.exe", "shellexperiencehost.exe", "runtimebroker.exe",
    "securityhealthservice.exe", "msmpeng.exe", "nissrv.exe", "taskmgr.exe", "conhost.exe", "wudfhost.exe",
    "dllhost.exe", "lsaiso.exe", "memcompression", "idle",
];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Frozen {
    pub pid: u32,
    pub name: String,
    pub created: u64,
}

pub struct Freezer {
    path: PathBuf,
}

pub fn is_protected_name(name: &str) -> bool {
    let n = name.to_lowercase();
    n.starts_with("boostora") || NEVER.contains(&n.as_str()) || boostora_common::anticheat::is_ac_process(&n)
}

#[cfg(windows)]
mod sys {
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_LIMITED_INFORMATION};

    const PROCESS_SUSPEND_RESUME: u32 = 0x0800;
    type NtFn = unsafe extern "system" fn(isize) -> i32;

    fn nt(name: &'static [u8]) -> Option<NtFn> {
        unsafe {
            let h = GetModuleHandleW(windows::core::w!("ntdll.dll")).ok()?;
            let p = GetProcAddress(h, windows::core::PCSTR(name.as_ptr()))?;
            Some(std::mem::transmute::<_, NtFn>(p))
        }
    }

    pub fn created(pid: u32) -> Option<u64> {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
            let ok = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).is_ok();
            let _ = CloseHandle(h);
            ok.then(|| ((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64)
        }
    }

    fn call(pid: u32, f: &'static [u8]) -> bool {
        let Some(func) = nt(f) else { return false };
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_ACCESS_RIGHTS(PROCESS_SUSPEND_RESUME), false, pid) else { return false };
            let r = func(h.0 as isize);
            let _ = CloseHandle(h);
            r >= 0
        }
    }
    pub fn suspend(pid: u32) -> bool {
        call(pid, b"NtSuspendProcess\0")
    }
    pub fn resume(pid: u32) -> bool {
        call(pid, b"NtResumeProcess\0")
    }
}

#[cfg(not(windows))]
mod sys {
    pub fn created(_: u32) -> Option<u64> {
        None
    }
    pub fn suspend(_: u32) -> bool {
        false
    }
    pub fn resume(_: u32) -> bool {
        false
    }
}

impl Freezer {
    pub fn new(base: PathBuf) -> Self {
        Self { path: base.join("frozen.json") }
    }

    fn load(&self) -> Vec<Frozen> {
        std::fs::read_to_string(&self.path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    fn save(&self, v: &[Frozen]) {
        if v.is_empty() {
            let _ = std::fs::remove_file(&self.path);
        } else if let Ok(j) = serde_json::to_string_pretty(v) {
            let _ = std::fs::write(&self.path, j);
        }
    }

    /// Suspende os processos cujo nome está em `names`. Devolve os nomes realmente congelados.
    pub fn freeze(&self, names: &[String], game_pid: u32, all: &[RunningProcess]) -> Vec<String> {
        let want: Vec<String> = names.iter().map(|n| n.trim().to_lowercase()).filter(|n| !n.is_empty()).collect();
        let mut state = self.load();
        let mut done: Vec<String> = Vec::new();
        for p in all {
            let n = p.exe_name.to_lowercase();
            if p.pid == game_pid || p.pid == std::process::id() || !want.contains(&n) || is_protected_name(&n) {
                continue;
            }
            if state.iter().any(|f| f.pid == p.pid) {
                continue;
            }
            let Some(created) = sys::created(p.pid) else { continue };
            // grava ANTES de suspender: se o daemon morrer entre os dois passos, o arranque retoma-o
            state.push(Frozen { pid: p.pid, name: p.exe_name.clone(), created });
            self.save(&state);
            if sys::suspend(p.pid) {
                if !done.contains(&p.exe_name) {
                    done.push(p.exe_name.clone());
                }
            } else {
                state.retain(|f| f.pid != p.pid);
                self.save(&state);
            }
        }
        done
    }

    /// Retoma tudo o que foi congelado (só se o PID ainda é o mesmo processo). Devolve quantos.
    pub fn resume_all(&self) -> usize {
        let state = self.load();
        if state.is_empty() {
            return 0;
        }
        let running = list_running_processes();
        let mut n = 0;
        for f in &state {
            let same = running.iter().any(|p| p.pid == f.pid && p.exe_name.eq_ignore_ascii_case(&f.name)) && sys::created(f.pid) == Some(f.created);
            if same && sys::resume(f.pid) {
                n += 1;
            }
        }
        self.save(&[]);
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_names() {
        assert!(is_protected_name("explorer.exe") && is_protected_name("SVCHOST.EXE") && is_protected_name("boostora-daemon.exe"));
        assert!(!is_protected_name("chrome.exe"));
    }

    #[cfg(windows)]
    #[test]
    fn real_freeze_and_resume_roundtrip() {
        use std::process::Command;
        let base = std::env::temp_dir().join(format!("boostora_freeze_{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        // processo inofensivo: ping a correr ~30 s
        let mut child = Command::new("ping").args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(400));
        let fz = Freezer::new(base.clone());
        // só o processo deste teste (outros ping.exe do sistema não interessam)
        let all: Vec<_> = list_running_processes().into_iter().filter(|p| p.pid == child.id() || p.exe_name.eq_ignore_ascii_case("explorer.exe")).collect();
        let frozen = fz.freeze(&["ping.exe".into(), "explorer.exe".into()], 0, &all);
        assert_eq!(frozen.len(), 1, "{frozen:?}");
        assert!(frozen.iter().all(|n| n.to_lowercase() == "ping.exe"), "explorer must never be frozen: {frozen:?}");
        assert!(base.join("frozen.json").exists());
        assert_eq!(fz.resume_all(), 1);
        assert!(!base.join("frozen.json").exists());
        let _ = child.kill();
        let _ = std::fs::remove_dir_all(&base);
    }
}
