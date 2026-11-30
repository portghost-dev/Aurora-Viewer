//! The color that tells one account's viewer from another's in the system
//! tray (`app/tray.rs`): several viewers can run at once, one per account,
//! and their tray icons would otherwise be the same.
//!
//! An account takes the first color no other account of this PC holds, the
//! first time it goes to the tray, and keeps it (`tray_color` in its
//! folder, `settings::account_dir`). The user changes it from the icon's
//! menu. Nothing of it shows while one account alone was ever used here
//! (`several`).
//!
//! Aurora's own: the Legacy Viewer has no tray icon.

use std::path::PathBuf;
use uuid::Uuid;

/// A tint: its name in the account's file, its color, and whether it is
/// light enough to take the black wolf over it where the others take the
/// white one.
pub struct Tint {
    pub key: &'static str,
    pub rgb: [u8; 3],
    pub light: bool,
}

/// In the order they are handed out.
pub const TINTS: [Tint; 8] = [
    Tint {
        key: "violet",
        rgb: [0x8B, 0x5C, 0xF6],
        light: false,
    },
    Tint {
        key: "blue",
        rgb: [0x81, 0x8C, 0xF8],
        light: false,
    },
    Tint {
        key: "teal",
        rgb: [0x5E, 0xEA, 0xD4],
        light: true,
    },
    Tint {
        key: "amber",
        rgb: [0xFC, 0xD3, 0x4D],
        light: true,
    },
    Tint {
        key: "rose",
        rgb: [0xF4, 0x72, 0xB6],
        light: false,
    },
    Tint {
        key: "gray",
        rgb: [0xC9, 0xD0, 0xE3],
        light: true,
    },
    Tint {
        key: "green",
        rgb: [0x4A, 0xDE, 0x80],
        light: true,
    },
    Tint {
        key: "red",
        rgb: [0xF8, 0x71, 0x71],
        light: false,
    },
];

const FILE: &str = "tray_color";

/// The tint's name, as the menu shows it.
pub fn label(tint: usize) -> &'static str {
    match TINTS.get(tint).map(|t| t.key) {
        Some("violet") => aurora_i18n::tr!("tray-color-violet"),
        Some("blue") => aurora_i18n::tr!("tray-color-blue"),
        Some("teal") => aurora_i18n::tr!("tray-color-teal"),
        Some("amber") => aurora_i18n::tr!("tray-color-amber"),
        Some("rose") => aurora_i18n::tr!("tray-color-rose"),
        Some("gray") => aurora_i18n::tr!("tray-color-gray"),
        Some("green") => aurora_i18n::tr!("tray-color-green"),
        _ => aurora_i18n::tr!("tray-color-red"),
    }
}

fn file(agent: &Uuid) -> PathBuf {
    crate::settings::account_dir(agent).join(FILE)
}

fn read(path: &std::path::Path) -> Option<usize> {
    let key = std::fs::read_to_string(path).ok()?;
    TINTS.iter().position(|t| t.key == key.trim())
}

/// The tints the accounts of this PC hold, by account folder.
fn held() -> Vec<(PathBuf, usize)> {
    let Ok(accounts) = std::fs::read_dir(crate::settings::accounts_dir()) else {
        return Vec::new();
    };
    accounts
        .flatten()
        .filter_map(|account| {
            let folder = account.path();
            read(&folder.join(FILE)).map(|tint| (folder, tint))
        })
        .collect()
}

/// The first tint of `TINTS` that `taken` leaves, or the one fewest hold.
fn first_free(taken: &[usize]) -> usize {
    (0..TINTS.len())
        .min_by_key(|tint| taken.iter().filter(|held| *held == tint).count())
        .unwrap_or(0)
}

/// The account's tint, chosen and kept at its first call.
pub fn of(agent: &Uuid) -> usize {
    let path = file(agent);
    if let Some(tint) = read(&path) {
        return tint;
    }
    let taken: Vec<usize> = held().into_iter().map(|(_, tint)| tint).collect();
    let tint = first_free(&taken);
    set(agent, tint);
    tint
}

/// The user's choice for the account.
pub fn set(agent: &Uuid, tint: usize) {
    let Some(chosen) = TINTS.get(tint) else {
        return;
    };
    let path = file(agent);
    if let Some(folder) = path.parent()
        && let Err(e) = std::fs::create_dir_all(folder)
    {
        log::warn!("tray color: no account folder ({e})");
        return;
    }
    if let Err(e) = std::fs::write(&path, chosen.key) {
        log::warn!("tray color: not kept ({e})");
    }
}

/// More than one account of this PC went to the tray: their icons, and what
/// floats on the desktop for them, say whose they are.
pub fn several() -> bool {
    held().len() > 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_free_tint_is_handed_out_in_order() {
        assert_eq!(first_free(&[]), 0);
        assert_eq!(first_free(&[0]), 1);
        assert_eq!(first_free(&[0, 1, 3]), 2);
        assert_eq!(first_free(&[2, 0, 1]), 3);
    }

    #[test]
    fn a_ninth_account_takes_the_tint_fewest_hold() {
        let all: Vec<usize> = (0..TINTS.len()).collect();
        assert_eq!(first_free(&all), 0);
        let mut twice = all.clone();
        twice.push(0);
        assert_eq!(first_free(&twice), 1);
    }

    #[test]
    fn every_tint_has_a_name_of_its_own() {
        let mut keys: Vec<_> = TINTS.iter().map(|t| t.key).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), TINTS.len());
    }
}
