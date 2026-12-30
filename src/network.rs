//! Computers and shares on the network, as GVfs's `network:///` lists them (its DNS-SD and WS-Discovery
//! backends do the looking). The listing itself runs on the GIO thread, in `devices.rs`.

use std::path::{Path, PathBuf};

/// The address that lists every computer found.
pub const NETWORK: &str = "network:///";

/// A computer, or a share on one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    pub uri: String,
}

/// What Other Locations or a server's page knows so far.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub found: Vec<Found>,
    /// Still looking: nothing listed doesn't mean nothing is there.
    pub busy: bool,
    pub error: Option<String>,
}

/// An address's scheme, host (with user and port) and path.
fn parts(uri: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = uri.split_once("://")?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    Some((scheme, host, path))
}

/// The host of `user@host:port`, and its port.
fn split_port(authority: &str) -> (&str, Option<&str>) {
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => (name, Some(port)),
        _ => (host, None),
    }
}

/// Whether `uri` is a file server and not a share on it. Its shares can be listed, but it has no
/// folder of its own.
pub fn is_server(uri: &str) -> bool {
    parts(uri).is_some_and(|(scheme, host, path)| {
        scheme.eq_ignore_ascii_case("smb") && !host.is_empty() && path.trim_matches('/').is_empty()
    })
}

/// A server's name for titles: `nas` for `smb://me@nas.local:445/`.
pub fn server_name(uri: &str) -> String {
    let host = parts(uri).map_or(uri, |(_, authority, _)| split_port(authority).0);
    let name = host.strip_suffix(".local").unwrap_or(host);
    glib::Uri::unescape_string(name, None).map(|n| n.to_string()).unwrap_or_else(|| name.to_string())
}

/// What kind of sharing an address is, and where, under a computer's name: a computer that shares in
/// two ways is listed twice.
pub fn describe(uri: &str) -> String {
    let Some((scheme, authority, _)) = parts(uri) else { return uri.to_string() };
    let kind = match scheme {
        "smb" => "Shared folders",
        "sftp" | "ssh" => "SSH",
        "dav" | "davs" | "dav+sd" | "davs+sd" => "WebDAV",
        "ftp" | "ftps" => "FTP",
        "afp" => "Apple file sharing",
        "nfs" => "NFS",
        other => other,
    };
    let host = split_port(authority).0;
    if host.is_empty() { kind.to_string() } else { format!("{kind} on {host}") }
}

/// A share's address with the port of the `server` listing it, which GVfs leaves out.
pub fn with_port(server: &str, share: &str) -> String {
    if let (Some((scheme, authority, _)), Some((s, a, path))) = (parts(server), parts(share)) {
        let (host, port) = split_port(authority);
        let (share_host, share_port) = split_port(a);
        if scheme == s && port.is_some() && share_port.is_none() && host.eq_ignore_ascii_case(share_host) {
            return format!("{s}://{authority}/{path}");
        }
    }
    share.to_string()
}

/// Sorted by name, without repeats or Windows's hidden shares (`C$`).
pub fn tidy(mut found: Vec<Found>) -> Vec<Found> {
    found.retain(|f| !f.name.ends_with('$'));
    found.sort_by_cached_key(|f| (f.name.to_lowercase(), f.uri.clone()));
    found.dedup();
    found
}

/// The Arch packages that would find more computers, and what each finds.
pub fn missing_backends() -> Vec<(&'static str, &'static str)> {
    let dir = std::env::var_os("GVFS_MOUNTABLE_DIR").map_or_else(|| "/usr/share/gvfs/mounts".into(), PathBuf::from);
    missing_in(&dir)
}

fn missing_in(dir: &Path) -> Vec<(&'static str, &'static str)> {
    [("dns-sd.mount", "gvfs-dnssd", "Macs, Linux computers and NAS boxes"), ("wsdd.mount", "gvfs-wsdd", "Windows PCs")]
        .into_iter()
        .filter(|(file, ..)| !dir.join(file).exists())
        .map(|(_, package, finds)| (package, finds))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_are_not_shares() {
        assert!(is_server("smb://nas"));
        assert!(is_server("smb://me@nas.local:1445/"));
        assert!(!is_server("smb://nas/music"));
        assert!(!is_server("smb:///"));
        assert!(!is_server("sftp://nas/"));
        assert!(!is_server("/home"));
    }

    #[test]
    fn names_servers() {
        assert_eq!(server_name("smb://me@nas.local:1445/"), "nas");
        assert_eq!(server_name("smb://OFFICE%20PC/"), "OFFICE PC");
        assert_eq!(describe("sftp://mini.local:22/"), "SSH on mini.local");
        assert_eq!(describe("smb://nas/"), "Shared folders on nas");
    }

    #[test]
    fn shares_keep_the_servers_port() {
        assert_eq!(with_port("smb://nas:1445/", "smb://nas/Music"), "smb://nas:1445/Music");
        assert_eq!(with_port("smb://me@nas:1445/", "smb://nas/Music"), "smb://me@nas:1445/Music");
        assert_eq!(with_port("smb://nas/", "smb://nas/Music"), "smb://nas/Music");
        assert_eq!(with_port("smb://office:1445/", "smb://nas/"), "smb://nas/");
        assert_eq!(with_port(NETWORK, "sftp://mini.local:22/"), "sftp://mini.local:22/");
    }

    #[test]
    fn tidies_lists() {
        let f = |name: &str| Found { name: name.into(), uri: format!("smb://nas/{name}") };
        assert_eq!(tidy(vec![f("music"), f("C$"), f("Backups"), f("music")]), vec![f("Backups"), f("music")]);
    }

    #[test]
    fn says_which_backends_are_missing() {
        let dir = std::env::temp_dir().join(format!("kista-mounts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("dns-sd.mount"), "").unwrap();
        assert_eq!(missing_in(&dir), vec![("gvfs-wsdd", "Windows PCs")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
