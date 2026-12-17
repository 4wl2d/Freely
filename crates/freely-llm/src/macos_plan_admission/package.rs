//! An ad hoc signature identifies a particular executable, not a publisher.
//! SignPlanHelpers.swift seals a fresh public key into each helper's Info.plist
//! before signing its code. The detached record is untrusted until BOTH the
//! signature and the running process's own key, role and cdhash check out.
//! A copied helper therefore cannot be paired with a new host or signing key.
use super::{denied, CDHASH_BYTES, HOST_ID, PANEL_ID, SESSION_ID};
use aws_lc_rs::signature::{UnparsedPublicKey, ED25519};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use objc2_core_foundation::{CFDictionary, CFNumber, CFString, CFType};
use objc2_security::{kSecCodeInfoFlags, kSecCodeInfoTeamIdentifier, SecCodeSignatureFlags};
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const DOMAIN: &[u8] = b"Freely/Plan/v1\0";
const ROLES: [&str; 3] = [HOST_ID, SESSION_ID, PANEL_ID];
const KEY_BYTES: usize = 32;
const HASH_BYTES: usize = ROLES.len() * CDHASH_BYTES;
const RECORD_BYTES: usize = KEY_BYTES + HASH_BYTES + 64;

pub(super) fn require_hardened_adhoc(info: &CFDictionary<CFString, CFType>) -> io::Result<()> {
    let bits = info
        .get(unsafe { kSecCodeInfoFlags })
        .and_then(|v| v.downcast::<CFNumber>().ok())
        .and_then(|v| v.as_i32())
        .ok_or_else(denied)?;
    let flags = SecCodeSignatureFlags::from_bits_retain(bits as u32);
    if !flags.contains(SecCodeSignatureFlags::Adhoc | SecCodeSignatureFlags::Runtime)
        || flags.contains(SecCodeSignatureFlags::LinkerSigned)
        || info.get(unsafe { kSecCodeInfoTeamIdentifier }).is_some()
    {
        return Err(denied());
    }
    Ok(())
}

pub(super) struct Binding {
    key: String,
    hashes: [u8; HASH_BYTES],
}

impl Binding {
    pub(super) fn read(sibling: &Path) -> io::Result<Self> {
        let contents = sibling.ancestors().nth(2).ok_or_else(denied)?;
        let path = contents.join("Resources/FreelyPlan.binding");
        let mut record = [0; RECORD_BYTES];
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| denied())?;
        let meta = file.metadata().map_err(|_| denied())?;
        if !meta.is_file() || meta.len() != RECORD_BYTES as u64 {
            return Err(denied());
        }
        file.read_exact(&mut record).map_err(|_| denied())?;
        Self::verify(&record)
    }

    fn verify(record: &[u8; RECORD_BYTES]) -> io::Result<Self> {
        let (key, rest) = record.split_at(KEY_BYTES);
        let (hashes, signature) = rest.split_at(HASH_BYTES);
        UnparsedPublicKey::new(&ED25519, key)
            .verify(&[DOMAIN, hashes].concat(), signature)
            .map_err(|_| denied())?;
        Ok(Self {
            key: STANDARD.encode(key),
            hashes: hashes.try_into().map_err(|_| denied())?,
        })
    }

    pub(super) fn requirement(&self, id: &str) -> io::Result<String> {
        let index = ROLES
            .iter()
            .position(|role| *role == id)
            .ok_or_else(denied)?;
        let start = index * CDHASH_BYTES;
        let hash: String = self.hashes[start..start + CDHASH_BYTES]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        // The only interpolated values are a fixed identifier, a canonical
        // base64 public key and a fixed-length hex hash.
        Ok(format!(
            "identifier \"{id}\" and info[FreelyPlanKey] = \"{}\" and cdhash H\"{hash}\"",
            self.key
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};

    fn signed_record() -> [u8; RECORD_BYTES] {
        let signer = Ed25519KeyPair::generate().unwrap();
        let hashes = [
            [0xab; CDHASH_BYTES],
            [0xcd; CDHASH_BYTES],
            [0xef; CDHASH_BYTES],
        ]
        .concat();
        let signature = signer.sign(&[DOMAIN, &hashes].concat());
        [signer.public_key().as_ref(), &hashes, signature.as_ref()]
            .concat()
            .try_into()
            .unwrap()
    }

    #[test]
    fn one_key_binds_the_ordered_roles_and_each_exact_hash() {
        let binding = Binding::verify(&signed_record()).unwrap();
        for (id, byte) in ROLES.into_iter().zip(["ab", "cd", "ef"]) {
            let requirement = binding.requirement(id).unwrap();
            assert!(requirement.contains(&format!("identifier \"{id}\"")));
            assert!(requirement.contains(&format!("info[FreelyPlanKey] = \"{}\"", binding.key)));
            assert!(requirement.ends_with(&format!("cdhash H\"{}\"", byte.repeat(CDHASH_BYTES))));
            assert!(super::super::parse_requirement(&requirement).is_ok());
        }
        assert!(binding.requirement("local.freely.app").is_err());
    }

    #[test]
    fn tampered_key_role_hashes_or_signature_cannot_authorize_peers() {
        let record = signed_record();
        for offset in [
            0,
            KEY_BYTES,
            KEY_BYTES + CDHASH_BYTES,
            KEY_BYTES + 2 * CDHASH_BYTES,
            RECORD_BYTES - 1,
        ] {
            let mut changed = record;
            changed[offset] ^= 1;
            assert!(Binding::verify(&changed).is_err());
        }
        let mut swapped = record;
        swapped[KEY_BYTES..KEY_BYTES + 2 * CDHASH_BYTES].rotate_left(CDHASH_BYTES);
        assert!(Binding::verify(&swapped).is_err());
    }
}
