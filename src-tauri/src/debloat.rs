//! Remoção de apps pré-instaladas do Windows que quase ninguém usa (só da conta atual).
//! Lista fechada: nunca toca na Loja, Xbox, Fotos, Calculadora, Câmara ou Terminal.

use crate::dns::ps;
use serde::Serialize;

pub struct AppDef {
    pub name: &'static str,
    pub title: &'static str,
}

pub const APPS: [AppDef; 16] = [
    AppDef { name: "Microsoft.BingNews", title: "Microsoft News" },
    AppDef { name: "Microsoft.BingWeather", title: "Weather" },
    AppDef { name: "Microsoft.GetHelp", title: "Get Help" },
    AppDef { name: "Microsoft.Getstarted", title: "Tips" },
    AppDef { name: "Microsoft.MicrosoftSolitaireCollection", title: "Solitaire Collection" },
    AppDef { name: "Microsoft.MicrosoftOfficeHub", title: "Microsoft 365 (Office hub)" },
    AppDef { name: "Microsoft.WindowsFeedbackHub", title: "Feedback Hub" },
    AppDef { name: "Microsoft.People", title: "People" },
    AppDef { name: "Microsoft.WindowsMaps", title: "Maps" },
    AppDef { name: "Microsoft.YourPhone", title: "Phone Link" },
    AppDef { name: "Clipchamp.Clipchamp", title: "Clipchamp" },
    AppDef { name: "Microsoft.MixedReality.Portal", title: "Mixed Reality Portal" },
    AppDef { name: "Microsoft.Microsoft3DViewer", title: "3D Viewer" },
    AppDef { name: "Microsoft.SkypeApp", title: "Skype" },
    AppDef { name: "Microsoft.PowerAutomateDesktop", title: "Power Automate" },
    AppDef { name: "Microsoft.ZuneVideo", title: "Movies & TV" },
];

#[derive(Serialize)]
pub struct BloatItem {
    pub name: String,
    pub title: String,
    pub installed: bool,
}

pub fn list() -> Result<Vec<BloatItem>, String> {
    let raw = ps("Get-AppxPackage | Select-Object -ExpandProperty Name | ConvertTo-Json -Compress")?;
    let names: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
    Ok(APPS
        .iter()
        .map(|a| BloatItem {
            name: a.name.into(),
            title: a.title.into(),
            installed: names.iter().any(|n| n.eq_ignore_ascii_case(a.name)),
        })
        .collect())
}

#[derive(Serialize)]
pub struct RemoveResult {
    pub name: String,
    pub ok: bool,
    pub message: String,
}

/// Só aceita nomes da lista fechada (nada que venha da interface é executado como código).
pub fn remove(names: &[String]) -> Vec<RemoveResult> {
    names
        .iter()
        .map(|n| {
            let Some(a) = APPS.iter().find(|a| a.name == n) else {
                return RemoveResult { name: n.clone(), ok: false, message: "Not on the allowed list.".into() };
            };
            match ps(&format!("Get-AppxPackage -Name '{}' | Remove-AppxPackage -ErrorAction Stop", a.name)) {
                Ok(_) => RemoveResult { name: n.clone(), ok: true, message: "Removed. You can reinstall it from the Microsoft Store.".into() },
                Err(e) => RemoveResult { name: n.clone(), ok: false, message: e },
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_never_includes_protected_apps() {
        for a in APPS.iter() {
            let n = a.name.to_ascii_lowercase();
            for banned in ["store", "xbox", "photos", "calculator", "camera", "terminal", "gaming", "desktopappinstaller", "windowsstore"] {
                assert!(!n.contains(banned), "{} is protected", a.name);
            }
        }
    }

    #[test]
    fn remove_rejects_unknown_names_without_running_anything() {
        let r = remove(&["Microsoft.WindowsStore".to_string(), "x'; calc; '".to_string()]);
        assert!(r.iter().all(|x| !x.ok));
    }

    #[cfg(windows)]
    #[test]
    fn real_list_is_read_only() {
        let l = list().unwrap();
        for i in &l {
            println!("{:45} installed={}", i.title, i.installed);
        }
        assert_eq!(l.len(), APPS.len());
    }
}
