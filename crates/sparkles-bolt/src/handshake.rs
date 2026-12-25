//! The version handshake (spec F29 §2.4).

/// The identification that starts a Bolt connection.
pub const MAGIC: [u8; 4] = [0x60, 0x60, 0xB0, 0x17];

/// The proposal that asks for the server's list of versions.
pub const MANIFEST: [u8; 4] = [0, 0, 1, 0xFF];

/// The answer when no version matches.
pub const NONE: [u8; 4] = [0; 4];

/// A minor version of Bolt 5 that the bridge speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Version {
    V5_4,
    V5_6,
    V5_8,
}

impl Version {
    /// The versions, the newest first.
    pub const ALL: [Version; 3] = [Version::V5_8, Version::V5_6, Version::V5_4];

    pub fn minor(self) -> u8 {
        match self {
            Version::V5_4 => 4,
            Version::V5_6 => 6,
            Version::V5_8 => 8,
        }
    }

    pub fn bytes(self) -> [u8; 4] {
        [0, 0, self.minor(), 5]
    }

    /// The `protocol_version` of a connection that used the manifest.
    pub fn name(self) -> &'static str {
        match self {
            Version::V5_4 => "5.4",
            Version::V5_6 => "5.6",
            Version::V5_8 => "5.8",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Version(Version),
    Manifest,
    None,
}

/// Choose among the client's four proposals, which are in its order of preference.
pub fn negotiate(proposals: &[u8; 16]) -> Choice {
    let (proposals, _) = proposals.as_chunks::<4>();
    for p in proposals {
        if *p == MANIFEST {
            return Choice::Manifest;
        }
        let [0, range, minor, 5] = *p else {
            continue;
        };
        let lowest = minor.saturating_sub(range);
        if let Some(v) = Version::ALL
            .into_iter()
            .find(|v| (lowest..=minor).contains(&v.minor()))
        {
            return Choice::Version(v);
        }
    }
    Choice::None
}

/// The answer to a [`MANIFEST`] proposal: the versions and no capabilities.
pub fn manifest() -> Vec<u8> {
    let mut out = MANIFEST.to_vec();
    out.push(Version::ALL.len() as u8);
    for v in Version::ALL {
        out.extend_from_slice(&v.bytes());
    }
    out.push(0);
    out
}

/// The version that a client picked from the manifest.
pub fn chosen(version: [u8; 4]) -> Option<Version> {
    Version::ALL.into_iter().find(|v| v.bytes() == version)
}

/// Read a byte of a variable-length integer that must be zero. `None` means that more
/// bytes follow, `Some(false)` that the number is not zero. `at` counts the bytes before.
pub fn zero(byte: u8, at: usize) -> Option<bool> {
    match byte {
        0 => Some(true),
        // a number of 64 bits has at most ten groups
        0x80 if at < 9 => None,
        _ => Some(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposals(list: &[[u8; 4]]) -> [u8; 16] {
        let mut out = [0; 16];
        for (i, p) in list.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(p);
        }
        out
    }

    /// The acceptance example B2.
    #[test]
    fn the_newest_common_version_is_chosen() {
        let of = |list: &[[u8; 4]]| negotiate(&proposals(list));
        assert_eq!(of(&[[0, 8, 8, 5]]), Choice::Version(Version::V5_8));
        assert_eq!(of(&[[0, 3, 7, 5]]), Choice::Version(Version::V5_6));
        assert_eq!(of(&[[0, 0, 4, 5]]), Choice::Version(Version::V5_4));
        for none in [[0, 0, 5, 5], [0, 2, 4, 4], [0, 0, 0, 3], [0, 0, 7, 5]] {
            assert_eq!(of(&[none]), Choice::None, "{none:?}");
        }
        // a range larger than its minor version, and one above every version here
        assert_eq!(of(&[[0, 9, 6, 5]]), Choice::Version(Version::V5_6));
        assert_eq!(of(&[[0, 255, 255, 5]]), Choice::Version(Version::V5_8));
        assert_eq!(of(&[[0, 1, 255, 5]]), Choice::None);
        // reserved bits, and the order of preference
        assert_eq!(of(&[[1, 0, 8, 5]]), Choice::None);
        assert_eq!(
            of(&[[0, 0, 0, 6], [0, 0, 4, 5], [0, 0, 8, 5]]),
            Choice::Version(Version::V5_4)
        );
        assert_eq!(of(&[MANIFEST, [0, 8, 8, 5]]), Choice::Manifest);
        assert_eq!(
            of(&[[0, 8, 8, 5], MANIFEST]),
            Choice::Version(Version::V5_8)
        );
        assert_eq!(of(&[]), Choice::None);
    }

    #[test]
    fn the_manifest_lists_every_version() {
        assert_eq!(
            manifest(),
            [0, 0, 1, 0xFF, 3, 0, 0, 8, 5, 0, 0, 6, 5, 0, 0, 4, 5, 0]
        );
        assert_eq!(chosen([0, 0, 6, 5]), Some(Version::V5_6));
        assert_eq!(chosen([0, 0, 7, 5]), None);
        assert_eq!(chosen([0, 1, 6, 5]), None);
    }

    #[test]
    fn a_capability_mask_must_be_zero() {
        assert_eq!(zero(0, 0), Some(true));
        assert_eq!(zero(0x80, 0), None);
        assert_eq!(zero(0x80, 9), Some(false));
        assert_eq!(zero(1, 1), Some(false));
        assert_eq!(zero(0x81, 0), Some(false));
    }
}
