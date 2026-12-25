//! Folder names travel as "modified UTF-7" (RFC 3501, 5.1.3): `Re&AOc-us` is `Reçus`.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";

pub fn decode(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let Some(len) = rest[start..].find('-') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let code = &rest[start + 1..start + len];
        if code.is_empty() {
            out.push('&');
        } else {
            match decode_run(code) {
                Some(text) => out.push_str(&text),
                None => out.push_str(&rest[start..=start + len]),
            }
        }
        rest = &rest[start + len + 1..];
    }
    out + rest
}

fn decode_run(code: &str) -> Option<String> {
    let (mut acc, mut bits, mut units) = (0u32, 0, Vec::new());
    for b in code.bytes() {
        let v = ALPHABET.iter().position(|&a| a == b)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 16 {
            bits -= 16;
            units.push((acc >> bits) as u16);
            acc &= (1 << bits) - 1;
        }
    }
    String::from_utf16(&units).ok()
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn folder_names() {
        assert_eq!(decode("INBOX"), "INBOX");
        assert_eq!(decode("Re&AOc-us"), "Reçus");
        assert_eq!(decode("&BB4EQgQ,BEAEMAQyBDsENQQ9BD0ESwQ1-"), "Отправленные");
        assert_eq!(decode("Research &- Development"), "Research & Development");
        assert_eq!(decode("broken &AO"), "broken &AO");
        assert_eq!(decode("[Gmail]/Messages envoy&AOk-s"), "[Gmail]/Messages envoyés");
    }
}
