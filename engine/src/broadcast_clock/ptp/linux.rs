//! Negative-only metadata preflight and separate raw descriptor sampling.
//! Neither operation opens a clock device, changes settings or grants lock.

// No production caller until a reviewed trusted descriptor provisioner exists.
#[allow(dead_code, reason = "private collector is not wired to any runtime")]
mod association;
pub mod sample;

use super::Source;
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::FileTypeExt,
    path::Path,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unavailable {
    InvalidInterface,
    InterfaceMissing,
    InterfaceChanged,
    PermissionDenied,
    NoAssociation,
    AmbiguousAssociation,
    WrongAssociation,
    MissingDevice,
    InvalidMetadata,
    /// Metadata is not proof of device identity, access, capabilities or lock.
    UnverifiedHardware,
}

fn reason(error: io::Error, absent: Unavailable) -> Unavailable {
    match error.kind() {
        io::ErrorKind::PermissionDenied => Unavailable::PermissionDenied,
        io::ErrorKind::NotFound => absent,
        _ => Unavailable::InvalidMetadata,
    }
}

/// Probe only the explicitly selected Linux netdev. Even a matching index,
/// single PHC path and character node never grant admission.
pub fn preflight(interface: &str, source: Source) -> Unavailable {
    inspect(
        Path::new("/sys/class/net"),
        Path::new("/dev"),
        interface,
        source,
    )
    .err()
    .unwrap_or(Unavailable::UnverifiedHardware)
}

fn inspect(net: &Path, dev: &Path, name: &str, source: Source) -> Result<(), Unavailable> {
    use Unavailable::*;
    if !(1..=15).contains(&name.len())
        || matches!(name, "." | "..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(InvalidInterface);
    }
    let path = net.join(name);
    let mut index = String::with_capacity(12);
    fs::File::open(path.join("ifindex"))
        .and_then(|f| f.take(12).read_to_string(&mut index))
        .map_err(|e| reason(e, InterfaceMissing))?;
    if index != format!("{}\n", source.ifindex) {
        return Err(InterfaceChanged);
    }
    let mut nodes = fs::read_dir(path.join("device/ptp")).map_err(|e| reason(e, NoAssociation))?;
    let only = nodes
        .next()
        .transpose()
        .map_err(|e| reason(e, NoAssociation))?
        .ok_or(NoAssociation)?;
    if nodes
        .next()
        .transpose()
        .map_err(|e| reason(e, NoAssociation))?
        .is_some()
    {
        return Err(AmbiguousAssociation);
    }
    let expected = format!("ptp{}", source.phc_index);
    if only.file_name() != expected.as_str() {
        return Err(WrongAssociation);
    }
    let node = fs::symlink_metadata(dev.join(expected)).map_err(|e| reason(e, MissingDevice))?;
    if !node.file_type().is_char_device() {
        return Err(InvalidMetadata);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broadcast_clock::{Domain, Profile};
    #[test]
    fn metadata_never_establishes_hardware_support() {
        use Unavailable::*;
        let source = Source {
            ifindex: 1.try_into().unwrap(),
            phc_index: 0,
            generation: 1.try_into().unwrap(),
            domain: Domain {
                profile: Profile::Aes67Ptp,
                number: 0,
                grandmaster: [1; 8],
                time_base: 0,
            },
        };
        for name in [
            "",
            ".",
            "..",
            "../bad",
            "/absolute",
            "bad\0name",
            "1234567890123456",
        ] {
            assert_eq!(preflight(name, source), InvalidInterface);
        }
        // Real loopback metadata only, no traffic or hardware access.
        assert!(matches!(
            preflight("lo", source),
            NoAssociation | InterfaceMissing | InterfaceChanged | PermissionDenied
        ));
        let root = std::env::temp_dir().join(format!(
            "cassist-ptp-{}-{}",
            std::process::id(),
            getrandom::u64().unwrap()
        ));
        fs::create_dir(&root).unwrap();
        let port = root.join("synthetic");
        let phc = port.join("device/ptp");
        fs::create_dir_all(&phc).unwrap();
        let probe = || inspect(&root, &root, "synthetic", source).unwrap_err();
        assert_eq!(probe(), InterfaceMissing);
        fs::write(port.join("ifindex"), "2\n").unwrap();
        assert_eq!(probe(), InterfaceChanged);
        fs::write(port.join("ifindex"), "1\n").unwrap();
        assert_eq!(probe(), NoAssociation);
        fs::create_dir(phc.join("ptp1")).unwrap();
        assert_eq!(probe(), WrongAssociation);
        fs::create_dir(phc.join("ptp0")).unwrap();
        assert_eq!(probe(), AmbiguousAssociation);
        fs::remove_dir(phc.join("ptp1")).unwrap();
        assert_eq!(probe(), MissingDevice);
        fs::write(root.join("ptp0"), []).unwrap();
        assert_eq!(probe(), InvalidMetadata);
        fs::remove_dir_all(root).unwrap();
    }
}
