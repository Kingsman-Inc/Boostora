//! Otimizador de DNS: mede o tempo de resposta real de cada resolver e aplica o escolhido
//! às ligações ativas, guardando os servidores originais para repor exatamente.

use serde::{Deserialize, Serialize};
use std::net::UdpSocket;
use std::path::Path;
use std::time::{Duration, Instant};

pub struct Provider {
    pub key: &'static str,
    pub name: &'static str,
    pub servers: [&'static str; 2],
}

pub const PROVIDERS: [Provider; 5] = [
    Provider { key: "cloudflare", name: "Cloudflare", servers: ["1.1.1.1", "1.0.0.1"] },
    Provider { key: "google", name: "Google", servers: ["8.8.8.8", "8.8.4.4"] },
    Provider { key: "quad9", name: "Quad9", servers: ["9.9.9.9", "149.112.112.112"] },
    Provider { key: "opendns", name: "OpenDNS", servers: ["208.67.222.222", "208.67.220.220"] },
    Provider { key: "adguard", name: "AdGuard", servers: ["94.140.14.14", "94.140.15.15"] },
];

const DOMAINS: [&str; 6] = ["google.com", "cloudflare.com", "steampowered.com", "epicgames.com", "riotgames.com", "microsoft.com"];

#[derive(Serialize, Clone)]
pub struct DnsResult {
    pub key: String,
    pub name: String,
    pub servers: Vec<String>,
    /// Mediana em ms; None se o resolver não respondeu.
    pub median_ms: Option<f64>,
    pub failed: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AdapterDns {
    pub index: u32,
    pub alias: String,
    pub guid: String,
    /// Servidores atuais (vazio = automático/DHCP).
    pub servers: Vec<String>,
    #[serde(default)]
    pub automatic: bool,
}

fn build_query(id: u16, name: &str) -> Vec<u8> {
    let mut q = vec![(id >> 8) as u8, id as u8, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in name.split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    q
}

/// Uma consulta UDP; devolve o RTT em ms se a resposta for válida (mesmo id, rcode 0).
fn query_once(server: &str, name: &str, id: u16) -> Option<f64> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.set_read_timeout(Some(Duration::from_millis(1500))).ok()?;
    sock.connect((server, 53)).ok()?;
    let q = build_query(id, name);
    let t = Instant::now();
    sock.send(&q).ok()?;
    let mut buf = [0u8; 512];
    let n = sock.recv(&mut buf).ok()?;
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    (n >= 12 && buf[0] == q[0] && buf[1] == q[1] && buf[3] & 0x0F == 0).then_some(ms)
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    Some(v[v.len() / 2])
}

fn bench(key: &str, name: &str, servers: &[String]) -> DnsResult {
    let mut times = Vec::new();
    let mut failed = 0;
    let mut id: u16 = 0x4200;
    // a 1.ª consulta aquece a ligação e não conta
    let _ = query_once(&servers[0], DOMAINS[0], id);
    for d in DOMAINS {
        for _ in 0..2 {
            id = id.wrapping_add(1);
            match query_once(&servers[0], d, id) {
                Some(ms) => times.push(ms),
                None => failed += 1,
            }
        }
    }
    DnsResult { key: key.into(), name: name.into(), servers: servers.to_vec(), median_ms: median(times), failed }
}

pub fn benchmark() -> Vec<DnsResult> {
    let mut out: Vec<DnsResult> = PROVIDERS
        .iter()
        .map(|p| bench(p.key, p.name, &p.servers.iter().map(|s| s.to_string()).collect::<Vec<_>>()))
        .collect();
    // o DNS atual (o do router/ISP)
    if let Some(a) = adapters().ok().and_then(|a| a.into_iter().find(|a| !a.servers.is_empty())) {
        out.push(bench("current", "Current (your ISP / router)", &a.servers));
    }
    out.sort_by(|a, b| {
        a.median_ms.unwrap_or(f64::MAX).partial_cmp(&b.median_ms.unwrap_or(f64::MAX)).unwrap()
    });
    out
}

/// Corre um executável sem janela e devolve o stdout (erro se o código de saída != 0).
#[cfg(windows)]
pub(crate) fn run_hidden(exe: &str, args: &[&str]) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new(exe).args(args).creation_flags(0x0800_0000).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(crate::textenc::decode_console(&out.stdout).trim().to_string())
    } else {
        let e = crate::textenc::decode_console(&out.stderr).trim().to_string();
        Err(if e.is_empty() { format!("{exe} failed") } else { e })
    }
}
#[cfg(not(windows))]
pub(crate) fn run_hidden(_: &str, _: &[&str]) -> Result<String, String> {
    Err("Windows only".into())
}

#[cfg(windows)]
pub(crate) fn ps(script: &str) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(crate::textenc::decode_console(&out.stdout).trim().to_string())
    } else {
        Err(crate::textenc::decode_console(&out.stderr).lines().next().unwrap_or("PowerShell failed").to_string())
    }
}
#[cfg(not(windows))]
pub(crate) fn ps(_: &str) -> Result<String, String> {
    Err("Windows only".into())
}

/// Ligações ativas com gateway IPv4 e os servidores DNS IPv4 que usam.
pub fn adapters() -> Result<Vec<AdapterDns>, String> {
    let script = "Get-NetIPConfiguration | Where-Object { $_.IPv4DefaultGateway -ne $null -and $_.NetAdapter.Status -eq 'Up' } | ForEach-Object { [pscustomobject]@{ index = [int]$_.InterfaceIndex; alias = $_.InterfaceAlias; guid = $_.NetAdapter.InterfaceGuid; servers = @($_.DNSServer | Where-Object { $_.AddressFamily -eq 2 } | ForEach-Object { $_.ServerAddresses } | ForEach-Object { $_ }) } } | ConvertTo-Json -Compress -Depth 3";
    let raw = ps(script)?;
    if raw.is_empty() {
        return Ok(vec![]);
    }
    let v: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let arr = if v.is_array() { v.as_array().cloned().unwrap_or_default() } else { vec![v] };
    Ok(arr
        .iter()
        .map(|a| {
            let guid = a["guid"].as_str().unwrap_or("").to_string();
            let servers: Vec<String> = match &a["servers"] {
                serde_json::Value::Array(x) => x.iter().filter_map(|s| s.as_str().map(String::from)).collect(),
                serde_json::Value::String(s) => vec![s.clone()],
                _ => vec![],
            };
            // "automático" = não há NameServer estático no registo desta interface
            let automatic = !is_static_dns(&guid);
            AdapterDns { index: a["index"].as_u64().unwrap_or(0) as u32, alias: a["alias"].as_str().unwrap_or("").into(), guid, servers, automatic }
        })
        .collect())
}

fn is_static_dns(guid: &str) -> bool {
    use winreg::enums::*;
    use winreg::RegKey;
    let path = format!(r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\{guid}");
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(path, KEY_READ)
        .ok()
        .and_then(|k| k.get_value::<String, _>("NameServer").ok())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

fn backup_path(base: &Path) -> std::path::PathBuf {
    base.join("dns_backup.json")
}

fn valid_ip(s: &str) -> bool {
    s.parse::<std::net::Ipv4Addr>().is_ok()
}

/// Aplica os servidores às ligações ativas (precisa de Administrador).
pub fn apply(base: &Path, key: &str) -> Result<String, String> {
    let p = PROVIDERS.iter().find(|p| p.key == key).ok_or("unknown DNS provider")?;
    let list = adapters()?;
    if list.is_empty() {
        return Err("No active network connection found.".into());
    }
    let bp = backup_path(base);
    if !bp.exists() {
        std::fs::write(&bp, serde_json::to_string_pretty(&list).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    }
    for a in &list {
        ps(&format!(
            "Set-DnsClientServerAddress -InterfaceIndex {} -ServerAddresses ('{}','{}') -ErrorAction Stop",
            a.index, p.servers[0], p.servers[1]
        ))?;
    }
    let _ = ps("Clear-DnsClientCache");
    Ok(format!("DNS set to {} on {} connection(s).", p.name, list.len()))
}

pub fn revert(base: &Path) -> Result<String, String> {
    let bp = backup_path(base);
    let raw = std::fs::read_to_string(&bp).map_err(|_| "There is no DNS backup (Boostora did not change your DNS).".to_string())?;
    let saved: Vec<AdapterDns> = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    for a in &saved {
        if a.automatic || a.servers.is_empty() {
            ps(&format!("Set-DnsClientServerAddress -InterfaceIndex {} -ResetServerAddresses -ErrorAction Stop", a.index))?;
        } else {
            let list = a.servers.iter().filter(|s| valid_ip(s)).map(|s| format!("'{s}'")).collect::<Vec<_>>().join(",");
            ps(&format!("Set-DnsClientServerAddress -InterfaceIndex {} -ServerAddresses ({list}) -ErrorAction Stop", a.index))?;
        }
    }
    let _ = ps("Clear-DnsClientCache");
    let _ = std::fs::remove_file(bp);
    Ok("Original DNS restored.".into())
}

pub fn has_backup(base: &Path) -> bool {
    backup_path(base).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_packet_is_well_formed() {
        let q = build_query(0x1234, "a.bc");
        assert_eq!(&q[..2], &[0x12, 0x34]);
        assert_eq!(&q[12..], &[1, b'a', 2, b'b', b'c', 0, 0, 1, 0, 1]);
    }

    #[test]
    fn median_works() {
        assert_eq!(median(vec![3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(vec![]), None);
    }

    #[cfg(windows)]
    #[test]
    fn real_benchmark_and_adapters() {
        let r = benchmark();
        for x in &r {
            println!("{:30} {:?} ms  failed {}", x.name, x.median_ms.map(|m| (m * 10.0).round() / 10.0), x.failed);
        }
        let a = adapters().unwrap();
        println!("adapters: {:?}", a);
        assert!(r.len() >= 5);
    }
}
