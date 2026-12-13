//! Deteção de anti-cheat e modo de proteção.
//!
//! Regra: quando um jogo tem anti-cheat, o Boostora não abre nem altera o processo do jogo.
//! Só faz alterações ao sistema e a outros processos (apps em segundo plano).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AntiCheatMode {
    /// Seguro se for detetado anti-cheat, completo caso contrário.
    #[default]
    Auto,
    /// Nunca toca no processo do jogo.
    Safe,
    /// Aplica tudo, mesmo com anti-cheat (por conta e risco do utilizador).
    Full,
}

const FOLDER_MARKERS: [&str; 15] = [
    "easyanticheat", "battleye", "beclient", "beservice", "anticheat", "anti-cheat",
    "vanguard", "xigncode", "gameguard", "punkbuster", "pnkbstr", "equ8", "faceit",
    "eac_launcher", "ricochet",
];

/// Executáveis de jogos online conhecidos. Cobre anti-cheats que não deixam marcas na pasta
/// (Vanguard, VAC da Steam) e jogos cujo anti-cheat é carregado pelo cliente.
const KNOWN_PROTECTED_EXES: &[&str] = &[
    // Riot Vanguard
    "valorant-win64-shipping.exe", "valorant.exe", "league of legends.exe", "riotclientservices.exe",
    "vgc.exe", "leagueclient.exe",
    // Valve VAC (não deixa pasta nem processo detetável)
    "cs2.exe", "csgo.exe", "dota2.exe", "hl2.exe", "left4dead2.exe", "tf_win64.exe",
    // Easy Anti-Cheat / BattlEye / outros
    "fortniteclient-win64-shipping.exe", "r5apex.exe", "r5apex_dx12.exe", "rainbowsix.exe",
    "rainbowsix_vulkan.exe", "tslgame.exe", "destiny2.exe", "deadbydaylight-win64-shipping.exe",
    "thefinals.exe", "haloinfinite.exe", "rustclient.exe", "escapefromtarkov.exe",
    "dayz_x64.exe", "huntgame.exe", "cod.exe", "modernwarfare.exe", "pubg.exe",
    "overwatch.exe", "tarkov.exe",
];

/// Processos de anti-cheat que só correm enquanto um jogo protegido está aberto.
const AC_PROCESSES: [&str; 6] = [
    "easyanticheat.exe", "easyanticheat_eos.exe", "beservice.exe", "beservice_x64.exe",
    "eaanticheat.gameservice.exe", "faceitclient.exe",
];

/// Pastas partilhadas (não são a pasta de um jogo). Evitam falsos positivos, por exemplo a
/// pasta BattlEye em AppData\Local, que existe quando o BattlEye está instalado para outro jogo.
fn is_shared_folder(dir: &Path) -> bool {
    let low = dir.to_string_lossy().to_ascii_lowercase().replace('/', "\\");
    [
        "\\appdata", "\\appdata\\local", "\\appdata\\roaming", "\\appdata\\locallow",
        "\\appdata\\local\\temp", "\\programdata", "\\program files", "\\program files (x86)",
        "\\steamapps", "\\common", "\\windows",
    ]
    .iter()
    .any(|x| low.ends_with(x))
        || dir.parent().is_none()
}

/// Sinais de anti-cheat na pasta do jogo e nas duas pastas acima.
pub fn detect_in_dir(exe_dir: &Path) -> Vec<String> {
    scan(exe_dir, true)
}

fn scan(exe_dir: &Path, skip_shared: bool) -> Vec<String> {
    let mut hits = Vec::new();
    let mut cur = Some(exe_dir);
    for _ in 0..3 {
        let Some(dir) = cur else { break };
        if skip_shared && is_shared_folder(dir) {
            break;
        }
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                let low = name.to_ascii_lowercase();
                if FOLDER_MARKERS.iter().any(|m| low.contains(m)) && !hits.contains(&name) {
                    hits.push(name);
                }
            }
        }
        cur = dir.parent();
    }
    hits
}

/// `true` se `exe` é um jogo online conhecido com anti-cheat (nunca se abre o processo).
pub fn is_known_protected_exe(exe: &str) -> bool {
    KNOWN_PROTECTED_EXES.contains(&exe.to_ascii_lowercase().as_str())
}

/// `true` se `name` é um processo de serviço de anti-cheat conhecido.
pub fn is_ac_process(name: &str) -> bool {
    AC_PROCESSES.contains(&name.to_ascii_lowercase().as_str())
}

/// `true` se `other` vive na mesma instalação que o jogo (ex.: o serviço de anti-cheat dentro da
/// pasta do jogo). Pastas partilhadas (Steam `common`, `Epic Games`, `Program Files`, ...) não
/// contam, para o anti-cheat de outro jogo aberto ao mesmo tempo não marcar este como protegido.
pub fn same_install(game: &Path, other: &Path) -> bool {
    const SHARED: [&str; 14] = [
        "program files", "program files (x86)", "users", "windows", "programdata", "steamapps",
        "common", "epic games", "games", "xboxgames", "windowsapps", "appdata", "local", "temp",
    ];
    let norm = |p: &Path| -> Vec<String> {
        p.to_string_lossy()
            .to_ascii_lowercase()
            .replace('/', "\\")
            .split('\\')
            .filter(|c| !c.is_empty())
            .map(String::from)
            .collect()
    };
    let (a, b) = (norm(game), norm(other));
    let n = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    n >= 2 && !SHARED.contains(&a[n - 1].as_str())
}

/// Junta pasta, executáveis conhecidos e processos de anti-cheat em execução.
pub fn detect<'a>(
    exe_name: &str,
    exe_path: Option<&Path>,
    running: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let mut hits = Vec::new();
    if KNOWN_PROTECTED_EXES.contains(&exe_name.to_ascii_lowercase().as_str()) {
        hits.push(format!("{exe_name} (known protected game)"));
    }
    if let Some(dir) = exe_path.and_then(|p| p.parent()) {
        hits.extend(detect_in_dir(dir));
    }
    for p in running {
        if AC_PROCESSES.contains(&p.to_ascii_lowercase().as_str()) && !hits.iter().any(|h| h == p) {
            hits.push(p.to_string());
        }
    }
    hits
}

/// `true` se o processo do jogo não deve ser tocado.
pub fn is_protected(mode: AntiCheatMode, detected: &[String]) -> bool {
    match mode {
        AntiCheatMode::Safe => true,
        AntiCheatMode::Full => false,
        AntiCheatMode::Auto => !detected.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_resolution() {
        let none: Vec<String> = vec![];
        let some = vec!["EasyAntiCheat".to_string()];
        assert!(!is_protected(AntiCheatMode::Auto, &none));
        assert!(is_protected(AntiCheatMode::Auto, &some));
        assert!(is_protected(AntiCheatMode::Safe, &none));
        assert!(!is_protected(AntiCheatMode::Full, &some));
    }

    #[test]
    fn anticheat_of_another_game_does_not_count() {
        let rl = Path::new(r"D:\Rocket League\rocketleague\Binaries\Win64\RocketLeague.exe");
        let rl_ac = Path::new(r"D:\Rocket League\rocketleague\Binaries\Win64\EasyAntiCheat_EOS.exe");
        assert!(same_install(rl, rl_ac));
        let other = Path::new(r"D:\SteamLibrary\steamapps\common\Foo\foo.exe");
        assert!(!same_install(other, rl_ac));
        let a = Path::new(r"D:\SteamLibrary\steamapps\common\A\a.exe");
        let b = Path::new(r"D:\SteamLibrary\steamapps\common\B\EasyAntiCheat.exe");
        assert!(!same_install(a, b));
        let tmp = Path::new(r"C:\Users\x\AppData\Local\Temp\t1\game.exe");
        assert!(!same_install(tmp, rl_ac));
        assert!(is_ac_process("EasyAntiCheat_EOS.exe") && !is_ac_process("chrome.exe"));
        assert!(is_known_protected_exe("VALORANT-Win64-Shipping.exe") && !is_known_protected_exe("eurotrucks2.exe"));
    }

    #[test]
    fn detects_by_exe_and_running_process() {
        let hits = detect("VALORANT-Win64-Shipping.exe", None, []);
        assert_eq!(hits.len(), 1);
        assert_eq!(detect("cs2.exe", None, []).len(), 1);
        assert!(detect("eurotrucks2.exe", None, []).is_empty());
        let hits = detect("game.exe", None, ["BEService.exe", "chrome.exe"]);
        assert_eq!(hits, vec!["BEService.exe".to_string()]);
        assert!(detect("game.exe", None, ["chrome.exe"]).is_empty());
    }

    #[test]
    fn detects_in_parent_folders() {
        let d = std::env::temp_dir().join(format!("cp_ac_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("Game/EasyAntiCheat")).unwrap();
        fs::create_dir_all(d.join("Game/bin")).unwrap();
        assert_eq!(scan(&d.join("Game/bin"), false), vec!["EasyAntiCheat".to_string()]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn shared_folders_are_not_game_folders() {
        assert!(is_shared_folder(Path::new(r"C:\Users\x\AppData\Local")));
        assert!(is_shared_folder(Path::new(r"C:\Program Files (x86)")));
        assert!(!is_shared_folder(Path::new(r"D:\Games\Cool Game\bin")));
    }
}
