//! The address of the relay, and the code that links an Android with it.

use url::{Host, Url};
use zeroize::Zeroizing;

/// Of the owner's key. The relay asks for the same.
pub const MIN_KEY_LENGTH: usize = 24;
const SCHEME: &str = "transferencia-relevo";

/// The address of the relay alone, however it was copied.
pub fn parse_address(text: &str) -> Result<Url, String> {
    let text = text.trim();
    let full = if text.contains("://") {
        text.to_owned()
    } else {
        format!("https://{text}")
    };
    let mut url = Url::parse(&full).map_err(|_| "Esa dirección no es válida.".to_owned())?;
    let is_this_device = match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Domain(name)) => name == "localhost",
        _ => false,
    };
    let is_safe = url.scheme() == "https" || (url.scheme() == "http" && is_this_device);
    if !is_safe || url.host().is_none() || !url.username().is_empty() || url.password().is_some() {
        return Err("La dirección debe empezar con https://".into());
    }
    url.set_path("");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// What the PC shows as a QR. It is good for one device and a few minutes, and never has the
/// owner's key.
pub fn link_uri(address: &str, code: &str) -> String {
    let mut uri = Url::parse(&format!("{SCHEME}://vincular")).expect("a fixed address");
    uri.query_pairs_mut().append_pair("relevo", address).append_pair("codigo", code);
    uri.into()
}

pub fn parse_link_uri(text: &str) -> Result<(Url, Zeroizing<String>), String> {
    let wrong = || "Ese código no es de un relevo. En el PC: Ajustes, Acceso remoto, Vincular un Android.".to_owned();
    let uri = Url::parse(text.trim()).map_err(|_| wrong())?;
    if uri.scheme() != SCHEME {
        return Err(wrong());
    }
    let find = |name: &str| uri.query_pairs().find(|(n, _)| n == name).map(|(_, v)| v.into_owned());
    let (address, code) = find("relevo").zip(find("codigo")).ok_or_else(wrong)?;
    if code.len() != 64 || !code.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(wrong());
    }
    Ok((parse_address(&address)?, Zeroizing::new(code)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_cleaned_and_never_plain_http() {
        for good in ["https://a.workers.dev", " a.workers.dev/mcp ", "https://a.workers.dev/x?y#z"] {
            assert_eq!(parse_address(good).unwrap().as_str(), "https://a.workers.dev/");
        }
        assert!(parse_address("http://localhost:8787").is_ok());
        for bad in ["", "http://a.workers.dev", "ftp://a", "https://u:p@a.dev", "https://"] {
            assert!(parse_address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_link_goes_and_comes_back() {
        let code = "ab".repeat(32);
        let (address, back) = parse_link_uri(&link_uri("https://a.workers.dev", &code)).unwrap();
        assert_eq!((address.as_str(), &*back), ("https://a.workers.dev/", &code));
        for bad in [
            "https://a.workers.dev".to_owned(),
            link_uri("https://a.workers.dev", "corto"),
            link_uri("http://a.workers.dev", &code),
            format!("{SCHEME}://vincular?codigo={code}"),
        ] {
            assert!(parse_link_uri(&bad).is_err(), "{bad}");
        }
    }
}
