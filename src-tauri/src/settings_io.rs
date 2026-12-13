//! Export / import of the user's profiles and mode settings as one JSON text.
//! Anything that comes from a file is checked before it is saved: size, shape, names, lists.

use boostora_common::profile::GameProfile;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const FORMAT: u32 = 1;
const MAX_BYTES: usize = 1_000_000;
const MAX_PROFILES: usize = 200;

#[derive(Serialize, Deserialize)]
pub struct Bundle {
    pub boostora_settings: u32,
    #[serde(default)]
    pub profiles: Vec<String>,
    #[serde(default)]
    pub ui: Value,
}

#[derive(Serialize, Default)]
pub struct Rejected {
    pub what: String,
    pub reason: String,
}

#[derive(Serialize, Default)]
pub struct Parsed {
    pub profiles: Vec<GameProfile>,
    pub rejected: Vec<Rejected>,
    pub ui: Value,
}

pub fn build(profiles: &[GameProfile], ui: Value) -> Result<String, String> {
    let mut list = Vec::new();
    for p in profiles {
        list.push(p.to_toml_string().map_err(|e| e.to_string())?);
    }
    serde_json::to_string_pretty(&Bundle { boostora_settings: FORMAT, profiles: list, ui }).map_err(|e| e.to_string())
}

/// Reads a bundle and keeps only what passes every check. Nothing is saved here.
pub fn parse(text: &str) -> Result<Parsed, String> {
    if text.len() > MAX_BYTES {
        return Err("This file is too big to be a Boostora settings file.".into());
    }
    let bundle: Bundle = serde_json::from_str(text).map_err(|_| "This is not a Boostora settings file.".to_string())?;
    if bundle.boostora_settings != FORMAT {
        return Err("This settings file is from a different version of Boostora.".into());
    }
    if bundle.profiles.len() > MAX_PROFILES {
        return Err("Too many profiles in this file.".into());
    }
    let mut out = Parsed { ui: bundle.ui, ..Default::default() };
    let mut seen = std::collections::HashSet::new();
    for (i, raw) in bundle.profiles.iter().enumerate() {
        let label = format!("profile {}", i + 1);
        if raw.len() > 60_000 {
            out.rejected.push(Rejected { what: label, reason: "too big".into() });
            continue;
        }
        match GameProfile::from_toml_str(raw).and_then(|p| p.check_imported().map(|_| p)) {
            Ok(p) => {
                if seen.insert(p.meta.id.clone()) {
                    out.profiles.push(p);
                } else {
                    out.rejected.push(Rejected { what: p.meta.name, reason: "same id twice in the file".into() });
                }
            }
            Err(e) => out.rejected.push(Rejected { what: label, reason: e.to_string() }),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prof(id: &str, exe: &str) -> String {
        format!("[meta]\nid = \"{id}\"\nname = \"N\"\nexecutable = \"{exe}\"\n[cpu]\n[system]\n")
    }

    #[test]
    fn roundtrip_keeps_valid_profiles() {
        let p = GameProfile::from_toml_str(&prof("a-1", "a.exe")).unwrap();
        let text = build(&[p.clone()], serde_json::json!({"mode": "gamer"})).unwrap();
        let r = parse(&text).unwrap();
        assert_eq!(r.profiles, vec![p]);
        assert!(r.rejected.is_empty());
        assert_eq!(r.ui["mode"], "gamer");
    }

    #[test]
    fn bad_profiles_are_rejected_not_saved() {
        let b = Bundle {
            boostora_settings: 1,
            profiles: vec![prof("ok", "ok.exe"), prof("x", "..\\evil.exe"), prof("ok", "dup.exe"), "garbage".into()],
            ui: Value::Null,
        };
        let r = parse(&serde_json::to_string(&b).unwrap()).unwrap();
        assert_eq!(r.profiles.len(), 1);
        assert_eq!(r.rejected.len(), 3);
    }

    #[test]
    fn wrong_files_are_refused() {
        assert!(parse("not json").is_err());
        assert!(parse("{\"boostora_settings\": 99}").is_err());
        assert!(parse(&"x".repeat(MAX_BYTES + 1)).is_err());
    }
}
