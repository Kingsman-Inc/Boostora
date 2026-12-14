//! Camadas de compatibilidade gráfica por jogo: DXVK (Direct3D 9/10/11 → Vulkan) e
//! dgVoodoo2 (DirectDraw / Direct3D 1–8 → Direct3D 11).
//!
//! Ambas funcionam colocando DLLs ao lado do `.exe` do jogo, por isso este módulo é conservador:
//! - só descarrega as versões FIXADAS abaixo, do GitHub oficial, e rejeita se o SHA-256 não bater;
//! - recusa jogos com anti-cheat conhecido (substituir DLLs do sistema pode dar ban);
//! - guarda cópia de qualquer ficheiro que vá substituir e escreve um manifesto com o hash de
//!   cada ficheiro instalado;
//! - a remoção só apaga ficheiros que ainda são exatamente os que instalou e restaura os backups.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Dxvk,
    Dgvoodoo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arch {
    X86,
    X64,
}

struct Pkg {
    id: &'static str,
    version: &'static str,
    url: &'static str,
    sha256: &'static str,
    file: &'static str,
    /// Ficheiros que têm de existir depois de extrair (validação do pacote).
    must_have: &'static [&'static str],
}

const DXVK: Pkg = Pkg {
    id: "dxvk",
    version: "3.2.1",
    url: "https://github.com/doitsujin/dxvk/releases/download/v3.2.1/dxvk-3.2.1.tar.gz",
    sha256: "18798917339c189a6b310f7f72a52fb85bbffc3b2c947b7934b5d271e522405c",
    file: "dxvk-3.2.1.tar.gz",
    must_have: &["dxvk-3.2.1/x32/d3d9.dll", "dxvk-3.2.1/x64/d3d11.dll", "dxvk-3.2.1/x64/dxgi.dll"],
};

const DGVOODOO: Pkg = Pkg {
    id: "dgvoodoo2",
    version: "2.87.6",
    url: "https://github.com/dege-diosg/dgVoodoo2/releases/download/2.87.6/dgVoodoo2_87_6.zip",
    sha256: "9afa493396feec7108f42a2d97661eef96bbaac5addf0dfb5cfbc3001cd76a0a",
    file: "dgVoodoo2_87_6.zip",
    must_have: &["MS/x86/DDraw.dll", "MS/x86/D3DImm.dll", "MS/x86/D3D8.dll", "dgVoodoo.conf", "dgVoodooCpl.exe"],
};

impl Kind {
    fn pkg(self) -> &'static Pkg {
        match self {
            Kind::Dxvk => &DXVK,
            Kind::Dgvoodoo => &DGVOODOO,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Kind::Dxvk => "DXVK",
            Kind::Dgvoodoo => "dgVoodoo2",
        }
    }
    fn id(self) -> &'static str {
        self.pkg().id
    }
}

// ---------------------------------------------------------------- utilitários

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Arquitetura de um executável PE (lê só o cabeçalho).
pub fn pe_arch(path: &Path) -> Result<Arch, String> {
    let mut head = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(4096).read_to_end(&mut head))
        .map_err(|e| format!("Could not read the executable: {e}"))?;
    pe_arch_from_bytes(&head)
}

fn pe_arch_from_bytes(b: &[u8]) -> Result<Arch, String> {
    let bad = || "The file is not a valid Windows executable.".to_string();
    if b.len() < 0x40 || &b[..2] != b"MZ" {
        return Err(bad());
    }
    let off = u32::from_le_bytes([b[0x3c], b[0x3d], b[0x3e], b[0x3f]]) as usize;
    if b.len() < off + 6 || &b[off..off + 4] != b"PE\0\0" {
        return Err(bad());
    }
    match u16::from_le_bytes([b[off + 4], b[off + 5]]) {
        0x014c => Ok(Arch::X86),
        0x8664 => Ok(Arch::X64),
        m => Err(format!("Unsupported executable architecture (0x{m:04x}).")),
    }
}

/// APIs gráficas referenciadas no executável (heurística: procura nomes de DLL/funções).
/// Jogos que carregam o Direct3D por um launcher ou outra DLL podem não aparecer.
pub fn detect_apis(bytes: &[u8]) -> Vec<&'static str> {
    const NEEDLES: [(&str, &str); 6] = [
        ("d3d11", "Direct3D 11"),
        ("d3d10", "Direct3D 10"),
        ("d3d9", "Direct3D 9"),
        ("d3d8", "Direct3D 8"),
        ("ddraw", "DirectDraw (DirectX 1–7)"),
        ("d3dim", "Direct3D 3–6"),
    ];
    let mut found = [false; 6];
    for i in 0..bytes.len() {
        if bytes[i] | 0x20 != b'd' {
            continue;
        }
        for (k, (needle, _)) in NEEDLES.iter().enumerate() {
            if !found[k]
                && bytes.len() >= i + needle.len()
                && bytes[i..i + needle.len()].eq_ignore_ascii_case(needle.as_bytes())
            {
                found[k] = true;
            }
        }
        if found.iter().all(|f| *f) {
            break;
        }
    }
    NEEDLES.iter().zip(found).filter(|(_, f)| *f).map(|((_, n), _)| *n).collect()
}

fn suggest(apis: &[&str]) -> Vec<Kind> {
    let mut out = Vec::new();
    if apis.iter().any(|a| matches!(*a, "Direct3D 11" | "Direct3D 10" | "Direct3D 9")) {
        out.push(Kind::Dxvk);
    }
    if apis.iter().any(|a| a.starts_with("DirectDraw") || matches!(*a, "Direct3D 8" | "Direct3D 3–6")) {
        out.push(Kind::Dgvoodoo);
    }
    out
}

#[cfg(test)]
use boostora_common::anticheat::detect_in_dir as detect_anticheat;

/// Pasta + lista de jogos online conhecidos (cobre o VAC e o Vanguard, que não deixam marcas na pasta).
fn detect_for_exe(exe: &Path) -> Vec<String> {
    let name = exe.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    boostora_common::anticheat::detect(&name, Some(exe), [])
}

// ---------------------------------------------------------------- biblioteca (download)

fn library_root() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Boostora")
        .join("wrappers")
}

fn pkg_dir(root: &Path, pkg: &Pkg) -> PathBuf {
    root.join(format!("{}-{}", pkg.id, pkg.version))
}

fn library_ready(root: &Path, pkg: &Pkg) -> bool {
    pkg_dir(root, pkg).join(".ok").is_file()
}

fn system_tool(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
        .join("System32")
        .join(name)
}

fn run_tool(mut cmd: Command, what: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().map_err(|e| format!("{what}: could not run ({e})."))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("{what} falhou: {}", crate::textenc::decode_console(&out.stderr).trim()))
    }
}

/// Garante que o pacote está na biblioteca local; descarrega e verifica o SHA-256 se faltar.
fn ensure_library(root: &Path, pkg: &Pkg) -> Result<PathBuf, String> {
    let dir = pkg_dir(root, pkg);
    if library_ready(root, pkg) {
        return Ok(dir);
    }
    fs::create_dir_all(root).map_err(|e| format!("Could not create the library: {e}"))?;
    let tmp = root.join(format!(".tmp-{}", pkg.id));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("extract")).map_err(|e| e.to_string())?;
    let archive = tmp.join(pkg.file);

    let mut curl = Command::new(system_tool("curl.exe"));
    curl.args(["--fail", "--location", "--silent", "--show-error", "--proto", "=https", "--proto-redir", "=https", "--max-time", "600", "--output"])
        .arg(&archive)
        .arg(pkg.url);
    let result = (|| -> Result<(), String> {
        run_tool(curl, "Download").map_err(|e| format!("{e} Check your internet connection."))?;
        let got = sha256_file(&archive).map_err(|e| e.to_string())?;
        if got != pkg.sha256 {
            return Err(format!(
                "Integrity check failed for {} (unexpected SHA-256). Nothing was installed.",
                pkg.file
            ));
        }
        let mut tar = Command::new(system_tool("tar.exe"));
        tar.arg("-xf").arg(&archive).arg("-C").arg(tmp.join("extract"));
        run_tool(tar, "Extraction")?;
        for rel in pkg.must_have {
            if !tmp.join("extract").join(rel).is_file() {
                return Err(format!("Pacote {} incompleto (falta {rel}).", pkg.file));
            }
        }
        let _ = fs::remove_dir_all(&dir);
        fs::rename(tmp.join("extract"), &dir).map_err(|e| e.to_string())?;
        fs::write(dir.join(".ok"), pkg.sha256).map_err(|e| e.to_string())
    })();
    let _ = fs::remove_dir_all(&tmp);
    result.map(|_| dir)
}

// ---------------------------------------------------------------- instalação

#[derive(Debug, Clone)]
struct PayloadFile {
    name: String,
    src: PathBuf,
    /// Remover na desinstalação mesmo que o utilizador a tenha alterado (ex.: dgVoodoo.conf).
    always_remove: bool,
    skip_if_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    name: String,
    sha256: String,
    always_remove: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    kind: Kind,
    version: String,
    arch: Arch,
    entries: Vec<Entry>,
    backups: Vec<String>,
}

fn manifest_path(dir: &Path, kind: Kind) -> PathBuf {
    dir.join(format!("boostora_{}.json", kind.id()))
}
fn backup_dir(dir: &Path, kind: Kind) -> PathBuf {
    dir.join(format!("boostora_backup_{}", kind.id()))
}

fn payload(kind: Kind, arch: Arch, pkg_root: &Path) -> Result<Vec<PayloadFile>, String> {
    let mk = |name: &str, src: PathBuf, always_remove: bool, skip: bool| PayloadFile {
        name: name.into(),
        src,
        always_remove,
        skip_if_exists: skip,
    };
    let files = match kind {
        Kind::Dxvk => {
            let sub = if arch == Arch::X64 { "x64" } else { "x32" };
            let d = pkg_root.join("dxvk-3.2.1").join(sub);
            ["d3d9.dll", "d3d10core.dll", "d3d11.dll", "dxgi.dll"]
                .iter()
                .map(|n| mk(n, d.join(n), false, false))
                .collect::<Vec<_>>()
        }
        Kind::Dgvoodoo => {
            if arch != Arch::X86 {
                return Err("dgVoodoo2 is for 32-bit games (DirectX 1–8). This executable is 64-bit; use DXVK if it is Direct3D 9/10/11.".into());
            }
            let d = pkg_root.join("MS").join("x86");
            let mut v: Vec<_> = ["DDraw.dll", "D3DImm.dll", "D3D8.dll"]
                .iter()
                .map(|n| mk(n, d.join(n), false, false))
                .collect();
            v.push(mk("dgVoodoo.conf", pkg_root.join("dgVoodoo.conf"), true, true));
            v.push(mk("dgVoodooCpl.exe", pkg_root.join("dgVoodooCpl.exe"), true, false));
            v
        }
    };
    if let Some(f) = files.iter().find(|f| !f.src.is_file()) {
        return Err(format!("Pacote incompleto: falta {}.", f.name));
    }
    Ok(files)
}

fn install_into(dir: &Path, kind: Kind, version: &str, arch: Arch, files: &[PayloadFile]) -> Result<Vec<String>, String> {
    let mp = manifest_path(dir, kind);
    if mp.exists() {
        return Err(format!("{} is already installed in this folder. Remove it first.", kind.label()));
    }
    let bk = backup_dir(dir, kind);
    if bk.exists() {
        return Err(format!("A previous backup exists at {}. Check it before continuing.", bk.display()));
    }
    let (mut entries, mut backups) = (Vec::<Entry>::new(), Vec::<String>::new());

    let result = (|| -> Result<(), String> {
        for f in files {
            let dest = dir.join(&f.name);
            if f.skip_if_exists && dest.exists() {
                continue;
            }
            if dest.exists() {
                fs::create_dir_all(&bk).map_err(|e| e.to_string())?;
                fs::rename(&dest, bk.join(&f.name)).map_err(|e| format!("Could not back up {}: {e}", f.name))?;
                backups.push(f.name.clone());
            }
            fs::copy(&f.src, &dest).map_err(|e| format!("Could not copy {}: {e}", f.name))?;
            let sha256 = sha256_file(&dest).map_err(|e| e.to_string())?;
            entries.push(Entry { name: f.name.clone(), sha256, always_remove: f.always_remove });
        }
        let m = Manifest { kind, version: version.into(), arch, entries: entries.clone(), backups: backups.clone() };
        fs::write(&mp, serde_json::to_string_pretty(&m).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
    })();

    if let Err(e) = result {
        for en in &entries {
            let _ = fs::remove_file(dir.join(&en.name));
        }
        for b in &backups {
            let _ = fs::rename(bk.join(b), dir.join(b));
        }
        let _ = fs::remove_dir(&bk);
        let _ = fs::remove_file(&mp);
        return Err(e);
    }
    Ok(entries.into_iter().map(|e| e.name).collect())
}

#[derive(Debug, Default, Serialize)]
pub struct UninstallReport {
    pub removed: Vec<String>,
    pub restored: Vec<String>,
    pub kept: Vec<String>,
}

fn read_manifest(dir: &Path, kind: Kind) -> Option<Manifest> {
    serde_json::from_str(&fs::read_to_string(manifest_path(dir, kind)).ok()?).ok()
}

fn uninstall_from(dir: &Path, kind: Kind) -> Result<UninstallReport, String> {
    let m = read_manifest(dir, kind).ok_or_else(|| format!("{} is not installed in this folder.", kind.label()))?;
    let bk = backup_dir(dir, kind);
    let mut rep = UninstallReport::default();

    for en in &m.entries {
        let p = dir.join(&en.name);
        if !p.exists() {
            continue;
        }
        let untouched = sha256_file(&p).map(|h| h == en.sha256).unwrap_or(false);
        if untouched || en.always_remove {
            match fs::remove_file(&p) {
                Ok(_) => rep.removed.push(en.name.clone()),
                Err(e) => rep.kept.push(format!("{} (em uso? {e})", en.name)),
            }
        } else {
            rep.kept.push(format!("{} (modified after install)", en.name));
        }
    }
    for b in &m.backups {
        let dst = dir.join(b);
        if dst.exists() {
            rep.kept.push(format!("{b} (backup original mantido em {})", bk.display()));
        } else if fs::rename(bk.join(b), &dst).is_ok() {
            rep.restored.push(b.clone());
        }
    }
    let _ = fs::remove_dir(&bk);
    let _ = fs::remove_file(manifest_path(dir, kind));
    Ok(rep)
}

// ---------------------------------------------------------------- API para a interface

#[derive(Debug, Serialize)]
pub struct WrapperStatus {
    pub kind: Kind,
    pub label: &'static str,
    pub version: &'static str,
    pub compatible: bool,
    pub note: Option<String>,
    pub installed: bool,
    pub intact: bool,
    pub library_ready: bool,
}

#[derive(Debug, Serialize)]
pub struct InspectReport {
    pub exe: String,
    pub dir: String,
    pub arch: Arch,
    pub apis: Vec<&'static str>,
    pub suggested: Vec<Kind>,
    pub anticheat: Vec<String>,
    pub vulkan: bool,
    pub wrappers: Vec<WrapperStatus>,
}

fn exe_target(path: &str) -> Result<(PathBuf, PathBuf), String> {
    let exe = PathBuf::from(path.trim().trim_matches('"'));
    let is_exe = exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !exe.is_file() || !is_exe {
        return Err("Provide the game .exe path (the DLLs must sit next to it).".into());
    }
    let dir = exe.parent().ok_or("Invalid game folder.")?.to_path_buf();
    Ok((exe, dir))
}

pub fn inspect(exe_path: &str) -> Result<InspectReport, String> {
    let (exe, dir) = exe_target(exe_path)?;
    let arch = pe_arch(&exe)?;
    let mut bytes = Vec::new();
    fs::File::open(&exe)
        .and_then(|f| f.take(96 * 1024 * 1024).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    let apis = detect_apis(&bytes);
    let root = library_root();

    let wrappers = [Kind::Dxvk, Kind::Dgvoodoo]
        .into_iter()
        .map(|kind| {
            let m = read_manifest(&dir, kind);
            let intact = m.as_ref().is_some_and(|m| {
                m.entries.iter().filter(|e| !e.always_remove).all(|e| {
                    sha256_file(&dir.join(&e.name)).map(|h| h == e.sha256).unwrap_or(false)
                })
            });
            let (compatible, note) = match (kind, arch) {
                (Kind::Dgvoodoo, Arch::X64) => (false, Some("32-bit games only (DirectX 1–8).".to_string())),
                _ => (true, None),
            };
            WrapperStatus {
                kind,
                label: kind.label(),
                version: kind.pkg().version,
                compatible,
                note,
                installed: m.is_some(),
                intact,
                library_ready: library_ready(&root, kind.pkg()),
            }
        })
        .collect();

    Ok(InspectReport {
        exe: exe.display().to_string(),
        dir: dir.display().to_string(),
        arch,
        suggested: suggest(&apis),
        apis,
        anticheat: detect_for_exe(&exe),
        vulkan: system_tool("vulkan-1.dll").is_file(),
        wrappers,
    })
}

pub fn install(kind: Kind, exe_path: &str) -> Result<String, String> {
    let (exe, dir) = exe_target(exe_path)?;
    let ac = detect_for_exe(&exe);
    if !ac.is_empty() {
        return Err(format!(
            "Installation blocked: anti-cheat signs were detected ({}). Replacing DirectX DLLs in these games can get you banned.",
            ac.join(", ")
        ));
    }
    let arch = pe_arch(&exe)?;
    if kind == Kind::Dxvk && !system_tool("vulkan-1.dll").is_file() {
        return Err("DXVK needs Vulkan, and vulkan-1.dll was not found. Update your GPU driver.".into());
    }
    let pkg = kind.pkg();
    let root = ensure_library(&library_root(), pkg)?;
    let files = payload(kind, arch, &root)?;
    let installed = install_into(&dir, kind, pkg.version, arch, &files)?;
    Ok(format!("{} {} instalado ({}). Podes reverter a qualquer momento.", kind.label(), pkg.version, installed.join(", ")))
}

pub fn uninstall(kind: Kind, exe_path: &str) -> Result<String, String> {
    let (_, dir) = exe_target(exe_path)?;
    let r = uninstall_from(&dir, kind)?;
    let mut msg = format!("{} removido ({} ficheiros", kind.label(), r.removed.len());
    if !r.restored.is_empty() {
        msg += &format!(", {} originais restaurados", r.restored.len());
    }
    msg += ").";
    if !r.kept.is_empty() {
        msg += &format!(" Mantidos: {}.", r.kept.join("; "));
    }
    Ok(msg)
}

/// Abre o painel de configuração do dgVoodoo2 (instalado ao lado do jogo).
pub fn open_dgvoodoo_config(exe_path: &str) -> Result<(), String> {
    let (_, dir) = exe_target(exe_path)?;
    if read_manifest(&dir, Kind::Dgvoodoo).is_none() {
        return Err("dgVoodoo2 is not installed in this folder.".into());
    }
    Command::new(dir.join("dgVoodooCpl.exe"))
        .current_dir(&dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not open dgVoodooCpl: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("boostora_wrap_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn fake_payload(root: &Path) -> Vec<PayloadFile> {
        fs::create_dir_all(root).unwrap();
        let mk = |n: &str, c: &str, always: bool, skip: bool| {
            fs::write(root.join(n), c).unwrap();
            PayloadFile { name: n.into(), src: root.join(n), always_remove: always, skip_if_exists: skip }
        };
        vec![mk("d3d9.dll", "dxvk-d3d9", false, false), mk("dxgi.dll", "dxvk-dxgi", false, false), mk("conf.txt", "conf", true, true)]
    }

    fn pe(machine: u16) -> Vec<u8> {
        let mut b = vec![0u8; 0x100];
        b[..2].copy_from_slice(b"MZ");
        b[0x3c] = 0x80;
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        b[0x84..0x86].copy_from_slice(&machine.to_le_bytes());
        b
    }

    #[test]
    fn sha256_matches_known_vector() {
        let d = tmp("sha");
        fs::write(d.join("abc"), "abc").unwrap();
        assert_eq!(sha256_file(&d.join("abc")).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn reads_pe_architecture() {
        assert_eq!(pe_arch_from_bytes(&pe(0x14c)), Ok(Arch::X86));
        assert_eq!(pe_arch_from_bytes(&pe(0x8664)), Ok(Arch::X64));
        assert!(pe_arch_from_bytes(&pe(0xaa64)).is_err());
        assert!(pe_arch_from_bytes(b"not an exe at all, just text........................................").is_err());
    }

    #[test]
    fn detects_directx_generations_and_suggests_the_right_wrapper() {
        let modern = b"\0\0D3D11.dll\0CreateDXGIFactory\0d3d9.dll";
        let apis = detect_apis(modern);
        assert_eq!(apis, vec!["Direct3D 11", "Direct3D 9"]);
        assert_eq!(suggest(&apis), vec![Kind::Dxvk]);

        let old = b"xxDDRAW.DLL\0xxd3d8.dll";
        let apis = detect_apis(old);
        assert_eq!(suggest(&apis), vec![Kind::Dgvoodoo]);
        assert!(detect_apis(b"nothing graphical here").is_empty());
    }

    #[test]
    fn blocks_known_anticheat_in_game_or_parent_folders() {
        let root = tmp("ac");
        fs::create_dir_all(root.join("Game/bin")).unwrap();
        assert!(detect_anticheat(&root.join("Game/bin")).is_empty());
        fs::create_dir_all(root.join("Game/EasyAntiCheat")).unwrap();
        assert_eq!(detect_anticheat(&root.join("Game/bin")), vec!["EasyAntiCheat".to_string()]);
    }

    #[test]
    fn install_backs_up_originals_and_uninstall_restores_them() {
        let game = tmp("game");
        let lib = tmp("lib");
        fs::write(game.join("d3d9.dll"), "ORIGINAL").unwrap();
        let files = fake_payload(&lib);

        let names = install_into(&game, Kind::Dxvk, "9.9", Arch::X64, &files).unwrap();
        assert_eq!(names, vec!["d3d9.dll", "dxgi.dll", "conf.txt"]);
        assert_eq!(fs::read_to_string(game.join("d3d9.dll")).unwrap(), "dxvk-d3d9");
        assert_eq!(fs::read_to_string(backup_dir(&game, Kind::Dxvk).join("d3d9.dll")).unwrap(), "ORIGINAL");
        assert!(install_into(&game, Kind::Dxvk, "9.9", Arch::X64, &files).is_err(), "must not install twice");

        let rep = uninstall_from(&game, Kind::Dxvk).unwrap();
        assert_eq!(rep.restored, vec!["d3d9.dll"]);
        assert_eq!(fs::read_to_string(game.join("d3d9.dll")).unwrap(), "ORIGINAL");
        assert!(!game.join("dxgi.dll").exists() && !game.join("conf.txt").exists());
        assert!(!backup_dir(&game, Kind::Dxvk).exists() && !manifest_path(&game, Kind::Dxvk).exists());
        let _ = fs::remove_dir_all(&game);
        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn uninstall_never_deletes_files_the_user_replaced() {
        let game = tmp("game2");
        let lib = tmp("lib2");
        let files = fake_payload(&lib);
        install_into(&game, Kind::Dxvk, "9.9", Arch::X64, &files).unwrap();
        fs::write(game.join("dxgi.dll"), "USER-SUPPLIED NEWER BUILD").unwrap();
        fs::write(game.join("conf.txt"), "edited by user").unwrap();

        let rep = uninstall_from(&game, Kind::Dxvk).unwrap();
        assert_eq!(fs::read_to_string(game.join("dxgi.dll")).unwrap(), "USER-SUPPLIED NEWER BUILD");
        assert!(rep.kept.iter().any(|k| k.starts_with("dxgi.dll")));
        assert!(!game.join("conf.txt").exists(), "config files we created are always removed");
        let _ = fs::remove_dir_all(&game);
        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn failed_install_rolls_everything_back() {
        let game = tmp("game3");
        let lib = tmp("lib3");
        fs::write(game.join("d3d9.dll"), "ORIGINAL").unwrap();
        let mut files = fake_payload(&lib);
        files[1].src = lib.join("does-not-exist.dll"); // falha a meio
        assert!(install_into(&game, Kind::Dxvk, "9.9", Arch::X64, &files).is_err());
        assert_eq!(fs::read_to_string(game.join("d3d9.dll")).unwrap(), "ORIGINAL");
        assert!(!manifest_path(&game, Kind::Dxvk).exists() && !game.join("dxgi.dll").exists());
        let _ = fs::remove_dir_all(&game);
        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn dgvoodoo_refuses_64_bit_games() {
        let lib = tmp("lib4");
        assert!(payload(Kind::Dgvoodoo, Arch::X64, &lib).unwrap_err().contains("32-bit"));
    }

    /// Descarrega os pacotes oficiais a sério (rede). Corre com: cargo test -p boostora-ui -- --ignored
    #[test]
    #[ignore]
    fn real_download_verifies_hash_and_provides_every_file() {
        let root = tmp("realdl");
        for kind in [Kind::Dxvk, Kind::Dgvoodoo] {
            let dir = ensure_library(&root, kind.pkg()).expect("download + extraction");
            for arch in [Arch::X86, Arch::X64] {
                match payload(kind, arch, &dir) {
                    Ok(files) => assert!(files.iter().all(|f| f.src.is_file())),
                    Err(e) => assert!(kind == Kind::Dgvoodoo && arch == Arch::X64, "{e}"),
                }
            }
        }
        // Instalação a sério numa pasta de jogo falsa (32 bits) e reversão.
        let game = tmp("realgame");
        let exe = game.join("old_game.exe");
        fs::write(&exe, pe(0x14c)).unwrap();
        fs::write(game.join("ddraw.dll"), "ORIGINAL-DDRAW").unwrap();
        let files = payload(Kind::Dgvoodoo, Arch::X86, &pkg_dir(&root, &DGVOODOO)).unwrap();
        install_into(&game, Kind::Dgvoodoo, "2.87.6", Arch::X86, &files).unwrap();
        assert!(fs::metadata(game.join("DDraw.dll")).unwrap().len() > 1000);
        uninstall_from(&game, Kind::Dgvoodoo).unwrap();
        assert_eq!(fs::read_to_string(game.join("ddraw.dll")).unwrap(), "ORIGINAL-DDRAW");
        assert!(!game.join("D3DImm.dll").exists() && !game.join("dgVoodooCpl.exe").exists());
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&game);
    }
}
