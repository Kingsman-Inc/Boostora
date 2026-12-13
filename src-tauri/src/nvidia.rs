//! Perfil global do driver NVIDIA (o equivalente ao Painel de Controlo NVIDIA, "Gerir definições 3D").
//! Usa o NVAPI (nvapi64.dll, já instalado com o driver) e o perfil base ("Global profile").
//! Guarda o valor original de cada definição e restaura-o exatamente (ou apaga a definição se
//! antes não existia). Só NVIDIA; em AMD/Intel diz que não está disponível.

use serde::{Deserialize, Serialize};
use std::path::Path;

pub struct Setting {
    pub key: &'static str,
    pub id: u32,
    pub value: u32,
    pub title: &'static str,
    pub desc: &'static str,
}

pub const SETTINGS: &[Setting] = &[
    Setting {
        key: "power",
        id: 0x1057EB71,
        value: 1,
        title: "Power management: prefer maximum performance",
        desc: "The GPU stays at its high clocks while a game runs instead of dropping to save power. Costs more power and heat.",
    },
    Setting {
        key: "prerender",
        id: 0x007BA09E,
        value: 1,
        title: "Maximum pre-rendered frames: 1",
        desc: "The CPU queues only one frame ahead of the GPU, which lowers input delay. In very CPU-bound games it can cost a little smoothness.",
    },
    Setting {
        key: "threaded",
        id: 0x20C1221E,
        value: 1,
        title: "Threaded optimization: on",
        desc: "Lets the driver use several CPU threads. Helps older OpenGL and DirectX 9/11 games.",
    },
];

#[derive(Serialize, Clone, Debug)]
pub struct Item {
    pub key: String,
    pub title: String,
    pub desc: String,
    /// valor atual no perfil global (None = não definido, o driver usa o seu valor por defeito)
    pub current: Option<u32>,
    pub wanted: u32,
    pub on: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct Status {
    pub available: bool,
    pub gpu: String,
    pub reason: String,
    pub items: Vec<Item>,
    pub has_backup: bool,
}

#[derive(Serialize, Deserialize, Default)]
struct Backup {
    /// key -> valor original (None = a definição não existia no perfil)
    orig: std::collections::BTreeMap<String, Option<u32>>,
}

fn backup_path(base: &Path) -> std::path::PathBuf {
    base.join("nvidia_backup.json")
}

fn load_backup(base: &Path) -> Backup {
    std::fs::read_to_string(backup_path(base)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

#[cfg(windows)]
mod api {
    use super::*;
    use std::ffi::c_void;
    use windows::core::PCWSTR;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    const SETTING_SIZE: usize = 12320;
    const OFF_ID: usize = 4100;
    const OFF_TYPE: usize = 4104;
    const OFF_LOC: usize = 4108;
    const OFF_CUR: usize = 8220;

    type Query = unsafe extern "C" fn(u32) -> *const c_void;
    type F0 = unsafe extern "C" fn() -> i32;
    type FCreate = unsafe extern "C" fn(*mut usize) -> i32;
    type F1 = unsafe extern "C" fn(usize) -> i32;
    type FBase = unsafe extern "C" fn(usize, *mut usize) -> i32;
    type FGet = unsafe extern "C" fn(usize, usize, u32, *mut u8) -> i32;
    type FSet = unsafe extern "C" fn(usize, usize, *mut u8) -> i32;
    type FId = unsafe extern "C" fn(usize, usize, u32) -> i32;

    pub struct Session {
        sess: usize,
        prof: usize,
        get: FGet,
        set: FSet,
        restore: FId,
        save: F1,
        destroy: F1,
    }

    impl Drop for Session {
        fn drop(&mut self) {
            unsafe { (self.destroy)(self.sess) };
        }
    }

    unsafe fn q<T: Copy>(query: Query, id: u32) -> Result<T, String> {
        let p = query(id);
        if p.is_null() {
            return Err(format!("NVAPI function {id:#x} not available in this driver"));
        }
        Ok(std::mem::transmute_copy::<*const c_void, T>(&p))
    }

    pub fn open() -> Result<Session, String> {
        unsafe {
            let name: Vec<u16> = "nvapi64.dll\0".encode_utf16().collect();
            let lib = LoadLibraryW(PCWSTR(name.as_ptr())).map_err(|_| "No NVIDIA driver found (nvapi64.dll missing)".to_string())?;
            let qp = GetProcAddress(lib, windows::core::s!("nvapi_QueryInterface")).ok_or("nvapi_QueryInterface missing")?;
            let query: Query = std::mem::transmute(qp);
            let init: F0 = q(query, 0x0150E828)?;
            if init() != 0 {
                return Err("NVAPI failed to initialize (no NVIDIA GPU active)".into());
            }
            let create: FCreate = q(query, 0x0694D52E)?;
            let load: F1 = q(query, 0x375DBD6B)?;
            let base: FBase = q(query, 0xDA8466A0)?;
            let get: FGet = q(query, 0x73BF8338)?;
            let set: FSet = q(query, 0x577DD202)?;
            let restore: FId = q(query, 0x53F0381E)?;
            let save: F1 = q(query, 0xFCBC7E14)?;
            let destroy: F1 = q(query, 0xDAD9CFF8)?;
            let mut sess = 0usize;
            if create(&mut sess) != 0 {
                return Err("Could not open a driver settings session".into());
            }
            let mut s = Session { sess, prof: 0, get, set, restore, save, destroy };
            if load(sess) != 0 {
                return Err("Could not load the driver settings".into());
            }
            let mut prof = 0usize;
            if base(sess, &mut prof) != 0 {
                return Err("Could not find the global driver profile".into());
            }
            s.prof = prof;
            Ok(s)
        }
    }

    impl Session {
        /// Some(valor) se a definição existe no perfil global; None se não está definida.
        pub fn read(&self, id: u32) -> Result<Option<u32>, String> {
            let mut buf = vec![0u8; SETTING_SIZE];
            buf[0..4].copy_from_slice(&((SETTING_SIZE as u32) | (1 << 16)).to_le_bytes());
            let r = unsafe { (self.get)(self.sess, self.prof, id, buf.as_mut_ptr()) };
            if r != 0 {
                // -160 = setting not found
                return if r == -160 { Ok(None) } else { Err(format!("NVAPI GetSetting error {r}")) };
            }
            let loc = u32::from_le_bytes(buf[OFF_LOC..OFF_LOC + 4].try_into().unwrap());
            if loc != 0 {
                return Ok(None); // vem do perfil predefinido do driver, não foi definida por nós
            }
            Ok(Some(u32::from_le_bytes(buf[OFF_CUR..OFF_CUR + 4].try_into().unwrap())))
        }

        pub fn write(&self, id: u32, value: u32) -> Result<(), String> {
            let mut buf = vec![0u8; SETTING_SIZE];
            buf[0..4].copy_from_slice(&((SETTING_SIZE as u32) | (1 << 16)).to_le_bytes());
            buf[OFF_ID..OFF_ID + 4].copy_from_slice(&id.to_le_bytes());
            buf[OFF_TYPE..OFF_TYPE + 4].copy_from_slice(&0u32.to_le_bytes()); // DWORD
            buf[OFF_CUR..OFF_CUR + 4].copy_from_slice(&value.to_le_bytes());
            let r = unsafe { (self.set)(self.sess, self.prof, buf.as_mut_ptr()) };
            if r != 0 {
                return Err(format!("NVAPI SetSetting error {r}"));
            }
            Ok(())
        }

        pub fn reset(&self, id: u32) -> Result<(), String> {
            let r = unsafe { (self.restore)(self.sess, self.prof, id) };
            if r != 0 && r != -160 {
                return Err(format!("NVAPI Restore error {r}"));
            }
            Ok(())
        }

        pub fn save(&self) -> Result<(), String> {
            let r = unsafe { (self.save)(self.sess) };
            if r != 0 {
                return Err(format!("NVAPI SaveSettings error {r} (try again as administrator)"));
            }
            Ok(())
        }
    }
}

fn gpu_name() -> String {
    crate::hw_stats::get_hw_stats().gpus.into_iter().find(|g| g.vendor.to_lowercase().contains("nvidia")).map(|g| g.name).unwrap_or_default()
}

pub fn status(base: &Path) -> Status {
    let mut st = Status { available: false, gpu: gpu_name(), reason: String::new(), items: vec![], has_backup: backup_path(base).exists() };
    #[cfg(windows)]
    {
        match api::open() {
            Err(e) => st.reason = e,
            Ok(s) => {
                st.available = true;
                for d in SETTINGS {
                    let cur = s.read(d.id).unwrap_or(None);
                    st.items.push(Item {
                        key: d.key.into(),
                        title: d.title.into(),
                        desc: d.desc.into(),
                        current: cur,
                        wanted: d.value,
                        on: cur == Some(d.value),
                    });
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        st.reason = "Windows only".into();
    }
    st
}

pub fn apply(base: &Path) -> Result<Status, String> {
    #[cfg(windows)]
    {
        let s = api::open()?;
        let mut bk = load_backup(base);
        for d in SETTINGS {
            let cur = s.read(d.id)?;
            bk.orig.entry(d.key.to_string()).or_insert(cur); // idempotente: não sobrescreve o original
        }
        std::fs::write(backup_path(base), serde_json::to_string_pretty(&bk).unwrap()).map_err(|e| e.to_string())?;
        for d in SETTINGS {
            s.write(d.id, d.value)?;
        }
        s.save()?;
        // confirma a ler de volta
        for d in SETTINGS {
            if s.read(d.id)? != Some(d.value) {
                return Err(format!("The driver did not keep '{}'", d.title));
            }
        }
    }
    Ok(status(base))
}

pub fn revert(base: &Path) -> Result<Status, String> {
    #[cfg(windows)]
    {
        let s = api::open()?;
        let bk = load_backup(base);
        for d in SETTINGS {
            match bk.orig.get(d.key) {
                Some(Some(v)) => s.write(d.id, *v)?,
                _ => s.reset(d.id)?,
            }
        }
        s.save()?;
        let _ = std::fs::remove_file(backup_path(base));
    }
    Ok(status(base))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore] // precisa de GPU NVIDIA real
    fn real_roundtrip() {
        let base = std::env::temp_dir().join("boostora_nv_test");
        let _ = std::fs::create_dir_all(&base);
        let before = status(&base);
        println!("{before:#?}");
        assert!(before.available, "{}", before.reason);
        let orig: Vec<Option<u32>> = before.items.iter().map(|i| i.current).collect();
        let after = apply(&base).unwrap();
        println!("{after:#?}");
        assert!(after.items.iter().all(|i| i.on));
        let reverted = revert(&base).unwrap();
        let back: Vec<Option<u32>> = reverted.items.iter().map(|i| i.current).collect();
        assert_eq!(orig, back);
        let _ = std::fs::remove_dir_all(&base);
    }
}
