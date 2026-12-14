//! Texto que vem de programas do Windows (bcdedit, powershell, reg, netsh...).
//! Em PT-PT esses programas escrevem na página de códigos OEM (850), não em UTF-8, e
//! `String::from_utf8_lossy` troca os acentos por `\u{FFFD}`. Aqui tenta-se UTF-8 e,
//! se falhar, usa-se a página de códigos do sistema.

/// Descodifica a saída de um programa de consola.
pub fn decode_console(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    #[cfg(windows)]
    {
        if let Some(s) = from_codepage(bytes, unsafe { windows::Win32::Globalization::GetOEMCP() }) {
            return s;
        }
        if let Some(s) = from_codepage(bytes, unsafe { windows::Win32::Globalization::GetACP() }) {
            return s;
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(windows)]
fn from_codepage(bytes: &[u8], cp: u32) -> Option<String> {
    use windows::Win32::Globalization::MultiByteToWideChar;
    use windows::Win32::Globalization::MULTI_BYTE_TO_WIDE_CHAR_FLAGS;
    if bytes.is_empty() {
        return Some(String::new());
    }
    unsafe {
        let n = MultiByteToWideChar(cp, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        if n <= 0 {
            return None;
        }
        let mut buf = vec![0u16; n as usize];
        let m = MultiByteToWideChar(cp, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut buf));
        if m <= 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..m as usize]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_passes_through() {
        assert_eq!(decode_console("Acesso negado — ação".as_bytes()), "Acesso negado — ação");
    }

    #[cfg(windows)]
    #[test]
    fn oem_850_accents_are_decoded() {
        // "Operação concluída" em CP850: ç=0x87, ã=0xC6, í=0xA1
        let bytes = [b'O', b'p', b'e', b'r', b'a', 0x87, 0xC6, b'o', b' ', b'c', b'o', b'n', b'c', b'l', b'u', 0xA1, b'd', b'a'];
        let out = decode_console(&bytes);
        assert!(!out.contains('\u{FFFD}'), "{out}");
        if unsafe { windows::Win32::Globalization::GetOEMCP() } == 850 {
            assert_eq!(out, "Operação concluída");
        }
    }

    #[test]
    fn garbage_never_panics() {
        let _ = decode_console(&[0xFF, 0xFE, 0x00, 0xC3, 0x28]);
    }
}
