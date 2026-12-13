//! Plano de energia próprio "Boostora Performance". Em vez de alterar o plano que o utilizador já
//! tem, cria uma cópia (de "Alto desempenho"), ajusta-a e ativa-a. Ao reverter, volta ao plano
//! anterior e apaga a cópia. Usa `powercfg` com GUIDs (independente do idioma do Windows).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const HIGH_PERF: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";
const PLAN_NAME: &str = "Boostora Performance";

/// (subgrupo, definição, valor, descrição). Só em corrente alternada (ligado à tomada).
const SETTINGS: &[(&str, &str, u32)] = &[
    ("54533251-82be-4824-96c1-47b60b740d00", "893dee8e-2bef-41e0-89c6-b55d0929964c", 100), // CPU mínimo 100%
    ("54533251-82be-4824-96c1-47b60b740d00", "bc5038f7-23e0-4960-96da-33abaf5935ec", 100), // CPU máximo 100%
    ("54533251-82be-4824-96c1-47b60b740d00", "be337238-0d82-4146-a960-4f3749d470c7", 2),   // boost agressivo
    ("54533251-82be-4824-96c1-47b60b740d00", "0cc5b647-c1df-4637-891a-dec35c318583", 100), // sem core parking
    ("2a737441-1930-4402-8d77-b2bebba308a3", "48e6b7a6-50f5-4782-a5d4-53bb8f07e226", 0),   // USB suspend off
    ("501a4d13-42af-4429-9fd1-a8218c268e20", "ee12f906-d277-404b-b6da-e5fa1a576df5", 0),   // PCIe ASPM off
    ("0012ee47-9041-4b5d-9b77-535fba8b1442", "6738e2c4-e8a5-4a42-b16a-e040e769756e", 0),   // disco nunca desliga
    ("19cbb8fa-5279-450e-9fac-8a3d34e8a9c5", "12bbebe6-58d6-4636-95bb-3217ef867c1a", 0),   // Wi-Fi: sem poupança de energia (menos latência e quebras)
    ("54533251-82be-4824-96c1-47b60b740d00", "36687f9e-e3a5-4dbf-b1dc-15eb381c6863", 0),   // preferência energia/desempenho: desempenho (Intel e AMD)
    ("54533251-82be-4824-96c1-47b60b740d00", "45bcc044-d885-43e2-8605-ee0ec6e96b59", 100), // política de boost do CPU: máxima
    ("54533251-82be-4824-96c1-47b60b740d00", "94d3a615-a899-4ac5-ae2b-e4d8f634367f", 1),   // arrefecimento ativo antes de baixar o clock
    ("44f3beca-a7c0-460e-9df2-bb8b99e0cba6", "3619c3f2-afb2-4afc-b0e9-e7fef372de36", 2),   // gráficos Intel: desempenho máximo
    ("e276e160-7cb0-43c6-b20b-73f5dce39954", "a1662ab2-9d34-4e53-ba8b-2639b9e20857", 3),   // gráficos AMD comutáveis: desempenho máximo
];

#[derive(Serialize, Deserialize, Default, Clone)]
struct State {
    plan: String,
    previous: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct Status {
    pub active: bool,
    pub exists: bool,
    pub active_name: String,
    pub plan_name: String,
}

fn state_path(base: &Path) -> PathBuf {
    base.join("powerplan.json")
}

fn load(base: &Path) -> State {
    std::fs::read_to_string(state_path(base)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn powercfg(args: &[&str]) -> Result<String, String> {
    let out = crate::dns::run_hidden("powercfg", args).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Extrai o primeiro GUID (8-4-4-4-12) de um texto.
fn first_guid(s: &str) -> Option<String> {
    let b: Vec<char> = s.chars().collect();
    let shape = [8usize, 4, 4, 4, 12];
    'outer: for i in 0..b.len() {
        let mut p = i;
        for (k, n) in shape.iter().enumerate() {
            for _ in 0..*n {
                if p >= b.len() || !b[p].is_ascii_hexdigit() {
                    continue 'outer;
                }
                p += 1;
            }
            if k < 4 {
                if p >= b.len() || b[p] != '-' {
                    continue 'outer;
                }
                p += 1;
            }
        }
        return Some(b[i..p].iter().collect::<String>().to_lowercase());
    }
    None
}

/// "GUID do esquema de energia: xxx  (Nome)" -> (guid, nome)
fn parse_active(s: &str) -> (String, String) {
    let g = first_guid(s).unwrap_or_default();
    let name = s.find('(').and_then(|a| s.rfind(')').filter(|b| *b > a).map(|b| s[a + 1..b].to_string())).unwrap_or_default();
    (g, name)
}

fn active() -> (String, String) {
    parse_active(&powercfg(&["/getactivescheme"]).unwrap_or_default())
}

pub fn status(base: &Path) -> Status {
    let st = load(base);
    let (g, name) = active();
    let list = powercfg(&["/list"]).unwrap_or_default().to_lowercase();
    let exists = !st.plan.is_empty() && list.contains(&st.plan);
    Status { active: exists && g == st.plan, exists, active_name: name, plan_name: PLAN_NAME.into() }
}

pub fn create(base: &Path) -> Result<Status, String> {
    let (prev, _) = active();
    if prev.is_empty() {
        return Err("Could not read the active power plan".into());
    }
    let old = load(base);
    if !old.plan.is_empty() && status(base).exists {
        // já existe: só reativa, mas lembra o plano que o utilizador tem agora (o guardado pode ser antigo)
        if prev != old.plan {
            let _ = std::fs::write(state_path(base), serde_json::to_string_pretty(&State { plan: old.plan.clone(), previous: prev.clone() }).unwrap());
        }
        powercfg(&["/setactive", &old.plan])?;
        return Ok(status(base));
    }
    // copia "Alto desempenho"; se não existir neste PC, copia o plano atual
    let out = powercfg(&["/duplicatescheme", HIGH_PERF]).or_else(|_| powercfg(&["/duplicatescheme", &prev]))?;
    let guid = first_guid(&out).ok_or("powercfg did not return the new plan id")?;
    powercfg(&["/changename", &guid, PLAN_NAME])?;
    for (sub, set, val) in SETTINGS {
        // alguns PCs não têm todas as definições (ex.: ASPM); ignora as que não existirem
        let _ = powercfg(&["/setacvalueindex", &guid, sub, set, &val.to_string()]);
    }
    let _ = std::fs::write(state_path(base), serde_json::to_string_pretty(&State { plan: guid.clone(), previous: prev }).unwrap());
    powercfg(&["/setactive", &guid])?;
    Ok(status(base))
}

pub fn remove(base: &Path) -> Result<Status, String> {
    let st = load(base);
    if st.plan.is_empty() {
        return Ok(status(base));
    }
    let list = powercfg(&["/list"]).unwrap_or_default().to_lowercase();
    let (cur, _) = active();
    if cur == st.plan {
        let back = if list.contains(&st.previous) && !st.previous.is_empty() { st.previous.clone() } else { HIGH_PERF.to_string() };
        powercfg(&["/setactive", &back])?;
    }
    let _ = powercfg(&["/delete", &st.plan]);
    let _ = std::fs::remove_file(state_path(base));
    Ok(status(base))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_guid_and_name() {
        let (g, n) = parse_active("GUID do Esquema de Energia: 381b4222-f694-41f0-9685-ff5bb260df2e  (Equilibrado)");
        assert_eq!(g, "381b4222-f694-41f0-9685-ff5bb260df2e");
        assert_eq!(n, "Equilibrado");
        let (_, n2) = parse_active("GUID: 4e25d418-6462-4ed6-a1cd-a4a89c9203d3  (Alto desempenho (Claude))");
        assert_eq!(n2, "Alto desempenho (Claude)");
        assert_eq!(first_guid("nada aqui"), None);
    }

    #[test]
    #[ignore] // mexe no plano de energia real, mas repõe-o
    fn real_roundtrip() {
        let base = std::env::temp_dir().join("boostora_pp_test");
        let _ = std::fs::create_dir_all(&base);
        let before = active();
        let s = create(&base).unwrap();
        assert!(s.active, "{s:?}");
        let s = remove(&base).unwrap();
        assert!(!s.exists);
        assert_eq!(active().0, before.0);
        let _ = std::fs::remove_dir_all(&base);
    }
}
