//! Negative-only metadata preflight and separate raw descriptor sampling.
//! Neither operation opens a clock device, changes settings or grants lock.

pub mod sample;

use super::Source;
use nix::{fcntl::OFlag, sys::stat};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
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
/// single PHC path and matching character node never grant admission.
/// Two metadata snapshots can detect changes, not atomicity or ABA reuse.
/// Assumes trusted kernel sysfs and `/dev` mounts; byte and entry limits are
/// not a syscall deadline or containment against hostile mounts.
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
    inspect_with(net, dev, name, source, device_node)
}

#[derive(Eq, PartialEq)]
struct Identity(u64, u64);

fn identity(meta: &fs::Metadata) -> Identity {
    Identity(meta.dev(), meta.ino())
}

type DeviceNumber = (u64, u64);

#[derive(Eq, PartialEq)]
struct DeviceNode {
    identity: Identity,
    number: DeviceNumber,
}

fn device_node(path: &Path) -> Result<DeviceNode, Unavailable> {
    use Unavailable::*;
    let meta = fs::symlink_metadata(path).map_err(|e| reason(e, MissingDevice))?;
    if !meta.file_type().is_char_device() {
        return Err(InvalidMetadata);
    }
    let rdev = meta.rdev();
    Ok(DeviceNode {
        identity: identity(&meta),
        number: (stat::major(rdev), stat::minor(rdev)),
    })
}

fn attribute(path: &Path, limit: u64, absent: Unavailable) -> Result<Vec<u8>, Unavailable> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_NOCTTY).bits())
        .open(path)
        .map_err(|e| reason(e, absent))?;
    if !file.metadata().map_err(|e| reason(e, absent))?.is_file() {
        return Err(Unavailable::InvalidMetadata);
    }
    let mut value = Vec::new();
    file.take(limit)
        .read_to_end(&mut value)
        .map_err(|e| reason(e, absent))?;
    Ok(value)
}

fn device_number(value: &[u8]) -> Option<DeviceNumber> {
    fn decimal(value: &str) -> Option<u64> {
        if value.is_empty()
            || (value.len() > 1 && value.starts_with('0'))
            || !value.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        value.parse::<u32>().ok().map(u64::from)
    }
    let (major, minor) = std::str::from_utf8(value)
        .ok()?
        .strip_suffix('\n')?
        .split_once(':')?;
    Some((decimal(major)?, decimal(minor)?))
}

fn inspect_with(
    net: &Path,
    dev: &Path,
    name: &str,
    source: Source,
    mut node_at: impl FnMut(&Path) -> Result<DeviceNode, Unavailable>,
) -> Result<(), Unavailable> {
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
    let expected = format!("ptp{}", source.phc_index);
    let expected_index = format!("{}\n", source.ifindex);
    let mut observe = || {
        // The interface symlink is provided by sysfs; the PHC leaf is a
        // registered device directory. Never open the /dev character node.
        let interface = fs::metadata(&path).map_err(|e| reason(e, InterfaceMissing))?;
        if attribute(&path.join("ifindex"), 12, InterfaceMissing)? != expected_index.as_bytes() {
            return Err(InterfaceChanged);
        }
        let mut nodes =
            fs::read_dir(path.join("device/ptp")).map_err(|e| reason(e, NoAssociation))?;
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
        if only.file_name() != expected.as_str() {
            return Err(WrongAssociation);
        }
        let leaf = only.path();
        let clock = fs::symlink_metadata(&leaf).map_err(|e| reason(e, NoAssociation))?;
        if !clock.is_dir() {
            return Err(InvalidMetadata);
        }
        let node = node_at(&dev.join(&expected))?;
        // Device core prints two unsigned 32-bit decimals, colon and LF.
        // A valid record is <=22 bytes; the read cap includes one extra byte.
        let raw = attribute(&leaf.join("dev"), 23, InvalidMetadata)?;
        if device_number(&raw).ok_or(InvalidMetadata)? != node.number {
            return Err(WrongAssociation);
        }
        Ok((identity(&interface), identity(&clock), node))
    };
    let (interface, clock, node) = observe()?;
    let (again_interface, again_clock, again_node) = observe()?;
    if interface != again_interface {
        return Err(InterfaceChanged);
    }
    if clock != again_clock || node != again_node {
        return Err(WrongAssociation);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broadcast_clock::{Domain, Profile};
    fn source() -> Source {
        Source {
            ifindex: 1.try_into().unwrap(),
            phc_index: 0,
            generation: 1.try_into().unwrap(),
            domain: Domain {
                profile: Profile::Aes67Ptp,
                number: 0,
                grandmaster: [1; 8],
                time_base: 0,
            },
        }
    }

    #[test]
    fn metadata_never_establishes_hardware_support() {
        use Unavailable::*;
        let source = source();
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
        assert_eq!(
            inspect_with(&root, &root, "synthetic", source, |_| {
                Err(reason(
                    io::ErrorKind::PermissionDenied.into(),
                    MissingDevice,
                ))
            }),
            Err(PermissionDenied)
        );
        assert_eq!(probe(), MissingDevice);
        fs::write(root.join("ptp0"), []).unwrap();
        assert_eq!(probe(), InvalidMetadata);
        std::os::unix::fs::symlink(root.join("ptp0"), root.join("alias")).unwrap();
        assert!(matches!(
            device_node(&root.join("alias")),
            Err(InvalidMetadata)
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_wrong_device_number_and_changed_identity_without_opening_node() {
        use Unavailable::*;
        let root = std::env::temp_dir().join(format!(
            "cassist-ptp-identity-{}-{}",
            std::process::id(),
            getrandom::u64().unwrap()
        ));
        fs::create_dir(&root).unwrap();
        let port = root.join("synthetic");
        let leaf = port.join("device/ptp/ptp0");
        fs::create_dir_all(&leaf).unwrap();
        fs::write(port.join("ifindex"), "1\n").unwrap();
        let number_attr = leaf.join("dev");
        fs::write(&number_attr, "240:0\n").unwrap();
        let node = |ino, number| {
            Ok(DeviceNode {
                identity: Identity(1, ino),
                number,
            })
        };
        let observe = |read: &mut dyn FnMut(&Path) -> Result<DeviceNode, Unavailable>| {
            inspect_with(&root, &root, "synthetic", source(), read)
        };
        assert_eq!(observe(&mut |_| node(1, (1, 3))), Err(WrongAssociation));
        assert_eq!(observe(&mut |_| node(1, (240, 0))), Ok(()));
        let mut ino = 0;
        assert_eq!(
            observe(&mut |_| {
                ino += 1;
                node(ino, (240, 0))
            }),
            Err(WrongAssociation)
        );
        fs::write(&number_attr, "240:0\ntrailing").unwrap();
        assert_eq!(observe(&mut |_| node(1, (240, 0))), Err(InvalidMetadata));
        fs::write(&number_attr, "240:0\n").unwrap();
        assert_eq!(
            observe(&mut |_| {
                fs::write(port.join("ifindex"), "2\n").unwrap();
                node(1, (240, 0))
            }),
            Err(InterfaceChanged)
        );
        fs::write(port.join("ifindex"), "1\n").unwrap();
        let mut replace_once = true;
        assert_eq!(
            observe(&mut |_| {
                if std::mem::take(&mut replace_once) {
                    fs::rename(&leaf, root.join("retired")).unwrap();
                    fs::create_dir(&leaf).unwrap();
                    fs::write(&number_attr, "240:0\n").unwrap();
                }
                node(1, (240, 0))
            }),
            Err(WrongAssociation)
        );
        assert_eq!(
            observe(&mut |_| {
                fs::remove_file(&number_attr).unwrap();
                node(1, (240, 0))
            }),
            Err(InvalidMetadata)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn device_number_is_exact_bounded_decimal() {
        assert_eq!(
            device_number(b"4294967295:4294967295\n"),
            Some((u32::MAX.into(), u32::MAX.into()))
        );
        for malformed in [
            b"240:0".as_slice(),
            b"+240:0\n",
            b"240:00\n",
            b"240:0\n\n",
            b"240:0:0\n",
            b"4294967296:0\n",
            b"\xff:0\n",
        ] {
            assert_eq!(device_number(malformed), None);
        }
    }
}
