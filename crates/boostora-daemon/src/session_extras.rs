//! Extras do Game Mode por jogo, todos no registo do utilizador (sem Administrador, sem tocar
//! no processo do jogo, por isso sem risco para anti-cheat):
//!
//! * GPU de alto desempenho para o jogo (útil em portáteis com GPU integrada + dedicada);
//! * ecrã inteiro exclusivo (desliga as "otimizações de ecrã inteiro" deste jogo);
//! * notificações silenciadas durante a sessão.
//!
//! Os dois primeiros só valem no próximo arranque do jogo, por isso ficam guardados até ao
//! "Restaurar" total. As notificações voltam ao que eram quando o jogo fecha. Os valores
//! originais ficam em `session_extras.json`, também usado para recuperar de um crash.

use boostora_common::profile::SessionConfig;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const GPU_PATH: &str = r"Software\Microsoft\DirectX\UserGpuPreferences";
const LAYERS_PATH: &str = r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers";
const TOAST_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\PushNotifications";
const FSO_FLAG: &str = "DISABLEDXMAXIMIZEDWINDOWEDMODE";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
enum Val {
    Dword(u32),
    Str(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Saved {
    path: String,
    name: String,
    orig: Option<Val>,
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    /// Fica até ao "Restaurar" total.
    #[serde(default)]
    persisted: Vec<Saved>,
    /// Volta ao original quando o jogo fecha.
    #[serde(default)]
    session: Vec<Saved>,
}

pub struct SessionExtras {
    path: PathBuf,
}

/// Junta um token ("~ DISABLE…") ao valor do Layers sem perder os que já lá estavam.
pub fn layers_with_flag(current: &str, flag: &str) -> String {
    let mut parts: Vec<&str> = current.split_whitespace().filter(|p| *p != "~").collect();
    if !parts.iter().any(|p| p.eq_ignore_ascii_case(flag)) {
        parts.push(flag);
    }
    format!("~ {}", parts.join(" "))
}

#[cfg(windows)]
mod reg {
    use super::Val;
    use winreg::enums::*;
    use winreg::RegKey;

    pub fn read(path: &str, name: &str) -> Option<Val> {
        let k = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(path, KEY_READ).ok()?;
        let raw = k.get_raw_value(name).ok()?;
        match raw.vtype {
            REG_DWORD => k.get_value::<u32, _>(name).ok().map(Val::Dword),
            REG_SZ | REG_EXPAND_SZ => k.get_value::<String, _>(name).ok().map(Val::Str),
            _ => None,
        }
    }
    pub fn write(path: &str, name: &str, v: &Val) -> bool {
        let Ok((k, _)) = RegKey::predef(HKEY_CURRENT_USER).create_subkey_with_flags(path, KEY_READ | KEY_WRITE) else {
            return false;
        };
        match v {
            Val::Dword(d) => k.set_value(name, d),
            Val::Str(s) => k.set_value(name, s),
        }
        .is_ok()
    }
    pub fn delete(path: &str, name: &str) {
        if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(path, KEY_READ | KEY_WRITE) {
            let _ = k.delete_value(name);
        }
    }
}

#[cfg(not(windows))]
mod reg {
    use super::Val;
    pub fn read(_: &str, _: &str) -> Option<Val> {
        None
    }
    pub fn write(_: &str, _: &str, _: &Val) -> bool {
        true
    }
    pub fn delete(_: &str, _: &str) {}
}

impl SessionExtras {
    pub fn new(base: PathBuf) -> Self {
        Self { path: base.join("session_extras.json") }
    }

    fn load(&self) -> State {
        std::fs::read_to_string(&self.path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    fn save(&self, s: &State) {
        if s.persisted.is_empty() && s.session.is_empty() {
            let _ = std::fs::remove_file(&self.path);
        } else if let Ok(j) = serde_json::to_string_pretty(s) {
            let _ = std::fs::write(&self.path, j);
        }
    }

    fn restore(list: &[Saved]) {
        for s in list.iter().rev() {
            match &s.orig {
                Some(v) => {
                    reg::write(&s.path, &s.name, v);
                }
                None => reg::delete(&s.path, &s.name),
            }
        }
    }

    /// Aplica a um valor e regista o original (uma só vez por chave: o 1.º original é o verdadeiro).
    fn set(list: &mut Vec<Saved>, other: &[Saved], path: &str, name: &str, v: Val) -> bool {
        if reg::read(path, name).as_ref() == Some(&v) {
            return false;
        }
        let known = |l: &[Saved]| l.iter().any(|s| s.path == path && s.name == name);
        if !known(list) && !known(other) {
            list.push(Saved { path: path.into(), name: name.into(), orig: reg::read(path, name) });
        }
        reg::write(path, name, &v)
    }

    /// Aplica o que o perfil pede. Devolve linhas para o registo de atividade.
    pub fn begin(&self, cfg: &SessionConfig, game_path: Option<&str>) -> Vec<String> {
        let mut st = self.load();
        let mut log = Vec::new();
        if let Some(exe) = game_path {
            if cfg.gpu_high_performance {
                let mut persisted = std::mem::take(&mut st.persisted);
                if Self::set(&mut persisted, &st.session, GPU_PATH, exe, Val::Str("GpuPreference=2;".into())) {
                    log.push("Windows set to use the high-performance GPU for this game (applies the next time it starts).".into());
                }
                st.persisted = persisted;
            }
            if cfg.disable_fullscreen_optimizations {
                let cur = match reg::read(LAYERS_PATH, exe) {
                    Some(Val::Str(s)) => s,
                    _ => String::new(),
                };
                let mut persisted = std::mem::take(&mut st.persisted);
                if Self::set(&mut persisted, &st.session, LAYERS_PATH, exe, Val::Str(layers_with_flag(&cur, FSO_FLAG))) {
                    log.push("Fullscreen optimisations turned off for this game (applies the next time it starts).".into());
                }
                st.persisted = persisted;
            }
        }
        if cfg.silence_notifications {
            let mut session = std::mem::take(&mut st.session);
            if Self::set(&mut session, &st.persisted, TOAST_PATH, "ToastEnabled", Val::Dword(0)) {
                log.push("Windows notifications silenced while you play.".into());
            }
            st.session = session;
        }
        self.save(&st);
        log
    }

    /// Fim do jogo (ou recuperação de crash): repõe só o que era por sessão.
    pub fn end_session(&self) -> usize {
        let mut st = self.load();
        let n = st.session.len();
        Self::restore(&st.session);
        st.session.clear();
        self.save(&st);
        n
    }

    /// "Restaurar" total: repõe também a GPU e o ecrã inteiro guardados.
    pub fn clear_all(&self) -> usize {
        let mut st = self.load();
        let n = st.session.len() + st.persisted.len();
        Self::restore(&st.session);
        Self::restore(&st.persisted);
        st.session.clear();
        st.persisted.clear();
        self.save(&st);
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_flag_keeps_existing_tokens_and_is_idempotent() {
        assert_eq!(layers_with_flag("", FSO_FLAG), "~ DISABLEDXMAXIMIZEDWINDOWEDMODE");
        let a = layers_with_flag("~ RUNASADMIN", FSO_FLAG);
        assert_eq!(a, "~ RUNASADMIN DISABLEDXMAXIMIZEDWINDOWEDMODE");
        assert_eq!(layers_with_flag(&a, FSO_FLAG), a);
    }

    #[cfg(windows)]
    #[test]
    fn begin_and_restore_roundtrip_in_real_registry() {
        let base = std::env::temp_dir().join(format!("boostora_extras_test_{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let x = SessionExtras::new(base.clone());
        let fake = r"C:\BoostoraTest\Game.exe";
        let cfg = SessionConfig { gpu_high_performance: true, disable_fullscreen_optimizations: true, silence_notifications: true };
        let toast_before = reg::read(TOAST_PATH, "ToastEnabled");
        let log = x.begin(&cfg, Some(fake));
        // se as notificações já estavam desligadas no Windows, não há nada a silenciar (só 2 entradas)
        let expected = if toast_before == Some(Val::Dword(0)) { 2 } else { 3 };
        assert_eq!(log.len(), expected, "{log:?}");
        assert_eq!(reg::read(GPU_PATH, fake), Some(Val::Str("GpuPreference=2;".into())));
        assert_eq!(reg::read(LAYERS_PATH, fake), Some(Val::Str("~ DISABLEDXMAXIMIZEDWINDOWEDMODE".into())));
        assert_eq!(reg::read(TOAST_PATH, "ToastEnabled"), Some(Val::Dword(0)));
        // repetir não regista de novo
        assert!(x.begin(&cfg, Some(fake)).is_empty());
        // fim do jogo: só as notificações voltam
        assert_eq!(x.end_session(), if toast_before == Some(Val::Dword(0)) { 0 } else { 1 });
        assert_eq!(reg::read(TOAST_PATH, "ToastEnabled"), toast_before);
        assert!(reg::read(GPU_PATH, fake).is_some());
        // restaurar total
        x.clear_all();
        assert_eq!(reg::read(GPU_PATH, fake), None);
        assert_eq!(reg::read(LAYERS_PATH, fake), None);
        assert!(!base.join("session_extras.json").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Uma atualização pára o daemon e abre outro: as preferências por jogo (GPU, ecrã inteiro) têm de
    /// sobreviver, tanto no registo como no ficheiro que o daemon novo lê.
    #[cfg(windows)]
    #[test]
    fn update_shutdown_keeps_per_game_preferences() {
        let base = std::env::temp_dir().join(format!("boostora_extras_upd_{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let fake = r"C:\BoostoraTest\UpdateKeep.exe";
        let cfg = SessionConfig { gpu_high_performance: true, disable_fullscreen_optimizations: true, silence_notifications: false };
        let old_daemon = SessionExtras::new(base.clone());
        old_daemon.begin(&cfg, Some(fake));
        assert!(reg::read(GPU_PATH, fake).is_some());
        // o que o Shutdown de uma atualização faz agora
        old_daemon.end_session();
        assert_eq!(reg::read(GPU_PATH, fake), Some(Val::Str("GpuPreference=2;".into())), "GPU preference lost");
        assert!(reg::read(LAYERS_PATH, fake).is_some(), "fullscreen flag lost");
        // o daemon novo arranca (end_session no arranque) e continua a conhecer o que guardou
        let new_daemon = SessionExtras::new(base.clone());
        new_daemon.end_session();
        assert!(reg::read(GPU_PATH, fake).is_some());
        assert!(base.join("session_extras.json").exists());
        // "Restaurar" pelo utilizador continua a repor tudo
        assert!(new_daemon.clear_all() >= 2);
        assert_eq!(reg::read(GPU_PATH, fake), None);
        assert_eq!(reg::read(LAYERS_PATH, fake), None);
        let _ = std::fs::remove_dir_all(&base);
    }
}
