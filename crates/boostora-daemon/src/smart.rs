//! Lógica do gestor inteligente de segundo plano e da deteção automática de jogos.
//! Só decisões (sem chamadas ao Windows), para ser testável.

use boostora_common::anticheat;
use std::collections::HashMap;
use std::time::Instant;

/// Uso mínimo de CPU (em núcleos) para um processo contar como "pesado" no segundo plano.
pub const MIN_HEAVY_CORES: f32 = 0.15;
/// Amostras seguidas acima do mínimo antes de agir (evita picos curtos).
pub const HEAVY_STREAK: u32 = 3;
/// Máximo de processos geridos por sessão.
pub const MAX_MANAGED: usize = 24;
/// Ticks seguidos com o mesmo jogo em primeiro plano antes de iniciar um perfil automático.
pub const AUTO_DETECT_TICKS: u32 = 3;

/// Nunca tocar: sistema Windows, shell, áudio, overlays/captura, anti-cheat e o próprio Boostora.
const NEVER_TOUCH: &[&str] = &[
    "system", "system idle process", "registry", "memory compression", "smss.exe", "csrss.exe",
    "wininit.exe", "winlogon.exe", "services.exe", "lsass.exe", "lsm.exe", "svchost.exe",
    "dwm.exe", "explorer.exe", "fontdrvhost.exe", "sihost.exe", "ctfmon.exe", "taskhostw.exe",
    "runtimebroker.exe", "searchhost.exe", "startmenuexperiencehost.exe", "textinputhost.exe",
    "shellexperiencehost.exe", "applicationframehost.exe", "conhost.exe", "wmiprvse.exe",
    "spoolsv.exe", "securityhealthservice.exe", "msmpeng.exe", "nissrv.exe", "audiodg.exe",
    "msedgewebview2.exe", "dllhost.exe", "taskmgr.exe", "lockapp.exe",
    // Boostora
    "boostora-ui.exe", "boostora-daemon.exe", "boostora-ai.exe",
    // Overlays, captura, streaming e áudio: o utilizador conta com eles durante o jogo
    "obs64.exe", "obs32.exe", "streamlabs desktop.exe", "nvcontainer.exe", "nvidia share.exe",
    "nvidia overlay.exe", "nvbroadcast.container.exe", "rtss.exe", "msiafterburner.exe",
    "radeonsoftware.exe", "amddvr.exe", "medal.exe", "overwolf.exe", "voicemeeter.exe",
    "voicemeeterpro.exe", "gamebarpresencewriter.exe", "gamebarftserver.exe", "gameoverlayui.exe",
    // Anti-cheat
    "easyanticheat.exe", "easyanticheat_eos.exe", "beservice.exe", "beservice_x64.exe", "vgc.exe",
    "faceitclient.exe", "eaanticheat.gameservice.exe",
];

/// Steam, launchers de jogos, clientes multijogador e ferramentas de desenvolvimento: o gestor
/// inteligente deixa-os em paz (o jogo ou o utilizador dependem deles).
const MANAGER_SKIP: &[&str] = &[
    "steam.exe", "steamwebhelper.exe", "steamservice.exe", "epicgameslauncher.exe",
    "epicwebhelper.exe", "galaxyclient.exe", "origin.exe", "eadesktop.exe", "ealauncher.exe",
    "upc.exe", "ubisoftconnect.exe", "battle.net.exe", "agent.exe", "riotclientservices.exe",
    "riotclientux.exe", "goggalaxy.exe", "xboxpcapp.exe", "gamingservices.exe",
    // ferramentas de desenvolvimento e terminais
    "code.exe", "cursor.exe", "windsurf.exe", "claude.exe", "python.exe", "pythonw.exe", "node.exe",
    "git.exe", "cargo.exe", "rustc.exe", "rust-analyzer.exe", "devenv.exe", "idea64.exe",
    "pycharm64.exe", "studio64.exe", "windowsterminal.exe", "wt.exe", "powershell.exe",
    "pwsh.exe", "cmd.exe", "wsl.exe", "wslhost.exe", "docker desktop.exe", "java.exe", "javaw.exe",
];

/// `true` se o gestor inteligente nunca deve mexer neste processo.
pub fn is_protected_from_manager(exe: &str) -> bool {
    let low = exe.to_ascii_lowercase();
    MANAGER_SKIP.contains(&low.as_str())
        || ["launcher", "truckersmp", "multiplayer", "anticheat"].iter().any(|w| low.contains(w))
}

/// Launchers / clientes de jogos: nunca se rebaixam, porque um jogo lançado por eles herda a
/// prioridade e a afinidade do launcher.
pub fn is_game_launcher(exe: &str) -> bool {
    let low = exe.to_ascii_lowercase();
    const L: &[&str] = &[
        "steam.exe", "steamwebhelper.exe", "steamservice.exe", "epicgameslauncher.exe",
        "epicwebhelper.exe", "galaxyclient.exe", "origin.exe", "eadesktop.exe", "ealauncher.exe",
        "upc.exe", "ubisoftconnect.exe", "battle.net.exe", "agent.exe", "riotclientservices.exe",
        "riotclientux.exe", "goggalaxy.exe", "xboxpcapp.exe", "gamingservices.exe",
    ];
    L.contains(&low.as_str())
        || ["launcher", "truckersmp", "multiplayer", "anticheat"].iter().any(|w| low.contains(w))
}

pub fn is_never_touch(exe: &str) -> bool {
    let low = exe.to_ascii_lowercase();
    NEVER_TOUCH.contains(&low.as_str())
        || low.contains("anticheat")
        || low.contains("easyanticheat")
        || low.starts_with("beservice")
}

/// Executáveis que não são jogos, mesmo estando em primeiro plano ou numa pasta de jogos.
const NOT_GAMES: &[&str] = &[
    "chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe",
    "vlc.exe", "mpc-hc.exe", "mpc-hc64.exe", "potplayer.exe", "potplayermini64.exe", "mpv.exe",
    "wmplayer.exe", "video.ui.exe", "powerpnt.exe", "winword.exe", "excel.exe", "mstsc.exe",
    "teams.exe", "ms-teams.exe", "zoom.exe", "vmware.exe", "vmware-vmx.exe", "virtualbox.exe",
    "virtualboxvm.exe", "code.exe", "devenv.exe", "steam.exe", "steamwebhelper.exe",
    "epicgameslauncher.exe", "galaxyclient.exe", "origin.exe", "eadesktop.exe", "upc.exe",
    "ubisoftconnect.exe", "battle.net.exe", "riotclientservices.exe", "riotclientux.exe",
    "discord.exe", "spotify.exe", "notepad.exe", "cmd.exe", "powershell.exe", "pwsh.exe",
    "windowsterminal.exe",
];

pub fn is_not_a_game(exe: &str) -> bool {
    let low = exe.to_ascii_lowercase();
    is_never_touch(&low)
        || NOT_GAMES.contains(&low.as_str())
        || ["launcher", "helper", "crash", "setup", "redist", "unins", "updater", "installer", "service"]
            .iter()
            .any(|w| low.contains(w))
}

const GAME_LIBRARIES: &[&str] = &[
    "\\steamapps\\common\\", "\\epic games\\", "\\gog galaxy\\games\\", "\\gog games\\",
    "\\xboxgames\\", "\\riot games\\", "\\ubisoft game launcher\\games\\", "\\ea games\\",
    "\\origin games\\",
];

pub fn in_game_library(path: &str) -> bool {
    let low = path.to_ascii_lowercase().replace('/', "\\");
    GAME_LIBRARIES.iter().any(|l| low.contains(l))
}

/// Decide se o processo em primeiro plano deve receber um perfil automático.
pub fn is_auto_game_candidate(exe: &str, path: Option<&str>, fullscreen: bool) -> bool {
    if is_not_a_game(exe) || !crate::ifeo::valid_exe_name(exe) {
        return false;
    }
    fullscreen || path.is_some_and(in_game_library)
}

/// Perfil genérico seguro para um jogo desconhecido (modo anti-cheat Auto).
pub fn auto_profile_toml(exe: &str) -> String {
    let stem = exe.trim_end_matches(".exe").trim_end_matches(".EXE");
    let id: String = stem
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!(
        "[meta]\nid = \"auto-{id}\"\nname = \"{stem}\"\nexecutable = \"{exe}\"\nenabled = true\nengine = \"Auto\"\ndescription = \"Automatic profile\"\nauthor = \"Boostora\"\n\n[cpu]\npriority = \"above_normal\"\n\n[system]\n"
    )
}

/// Mede o uso de CPU por processo entre duas amostras.
#[derive(Default)]
pub struct CpuTracker {
    last: HashMap<u32, (Instant, u64)>,
    streak: HashMap<u32, u32>,
}

impl CpuTracker {
    /// Regista uma amostra e devolve `true` se o processo está "pesado" há `HEAVY_STREAK` amostras.
    pub fn observe(&mut self, pid: u32, now: Instant, cpu_100ns: u64) -> bool {
        let heavy = match self.last.insert(pid, (now, cpu_100ns)) {
            Some((t0, c0)) if cpu_100ns >= c0 => {
                let wall = now.duration_since(t0).as_secs_f64();
                wall > 0.5 && ((cpu_100ns - c0) as f64 / 1e7 / wall) as f32 >= MIN_HEAVY_CORES
            }
            _ => false,
        };
        let n = self.streak.entry(pid).or_insert(0);
        *n = if heavy { *n + 1 } else { 0 };
        *n >= HEAVY_STREAK
    }

    /// Esquece processos que já não existem.
    pub fn retain(&mut self, alive: impl Fn(u32) -> bool) {
        self.last.retain(|p, _| alive(*p));
        self.streak.retain(|p, _| alive(*p));
    }

    pub fn clear(&mut self) {
        self.last.clear();
        self.streak.clear();
    }
}

/// Jogo conhecido com anti-cheat? (para não gerir processos do próprio jogo).
pub fn is_known_protected_game(exe: &str) -> bool {
    !anticheat::detect(exe, None, []).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn system_and_anticheat_are_never_touched() {
        assert!(is_never_touch("svchost.exe"));
        assert!(is_never_touch("DWM.exe"));
        assert!(is_never_touch("EasyAntiCheat_EOS.exe"));
        assert!(is_never_touch("BEService_x64.exe"));
        assert!(is_never_touch("obs64.exe"));
        assert!(!is_never_touch("chrome.exe"));
        assert!(!is_never_touch("onedrive.exe"));
    }

    #[test]
    fn manager_skips_launchers_steam_and_dev_tools() {
        for n in ["steam.exe", "SteamWebHelper.exe", "TruckersMP-Launcher.exe", "Code.exe", "claude.exe", "python.exe", "EpicGamesLauncher.exe"] {
            assert!(is_protected_from_manager(n), "{n}");
        }
        for n in ["chrome.exe", "OneDrive.exe", "Spotify.exe", "BackgroundDownload.exe"] {
            assert!(!is_protected_from_manager(n), "{n}");
        }
    }

    #[test]
    fn auto_candidates() {
        assert!(is_auto_game_candidate("Hades.exe", Some(r"C:\Program Files (x86)\Steam\steamapps\common\Hades\Hades.exe"), false));
        assert!(is_auto_game_candidate("mygame.exe", Some(r"D:\Stuff\mygame.exe"), true));
        assert!(!is_auto_game_candidate("mygame.exe", Some(r"D:\Stuff\mygame.exe"), false));
        assert!(!is_auto_game_candidate("chrome.exe", None, true));
        assert!(!is_auto_game_candidate("vlc.exe", None, true));
        assert!(!is_auto_game_candidate("GameLauncher.exe", Some(r"C:\Epic Games\x\GameLauncher.exe"), true));
        assert!(!is_auto_game_candidate("..\\evil.exe", None, true));
    }

    #[test]
    fn auto_profile_parses() {
        let p = boostora_common::profile::GameProfile::from_toml_str(&auto_profile_toml("My Game (x64).exe")).unwrap();
        assert_eq!(p.meta.executable, "My Game (x64).exe");
        assert_eq!(p.meta.id, "auto-my_game__x64_");
        assert!(p.background.dynamic_manager);
        assert_eq!(p.meta.anti_cheat_mode, anticheat::AntiCheatMode::Auto);
    }

    #[test]
    fn tracker_needs_a_sustained_streak() {
        let mut t = CpuTracker::default();
        let t0 = Instant::now();
        // 0.3 núcleos: +3s de CPU por 10s -> 3e7 em 100ns
        assert!(!t.observe(7, t0, 0));
        assert!(!t.observe(7, t0 + Duration::from_secs(3), 9_000_000));
        assert!(!t.observe(7, t0 + Duration::from_secs(6), 18_000_000));
        assert!(t.observe(7, t0 + Duration::from_secs(9), 27_000_000));
        // ocioso: a sequência volta a zero
        assert!(!t.observe(7, t0 + Duration::from_secs(12), 27_000_100));
        assert!(!t.observe(7, t0 + Duration::from_secs(15), 36_000_000));
        // carga leve (0.05 nucleos) nunca conta como pesada
        let mut l = CpuTracker::default();
        for i in 0..6u64 {
            assert!(!l.observe(9, t0 + Duration::from_secs(3 * i), i * 1_500_000));
        }
    }
}
