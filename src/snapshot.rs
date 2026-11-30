//! Undo journal. Every `apply` writes a snapshot holding the undo actions of
//! each change it made, saved after every step so an interrupted run is
//! still undoable.

use crate::android::{Action, DeviceInfo};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub summary: String,
    pub undo: Vec<Action>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    pub created: String,
    pub device: DeviceInfo,
    pub profile: String,
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub undone: bool,
}

impl Snapshot {
    /// Undo actions in the order they must run: last change first.
    pub fn undo_actions(&self) -> Vec<(usize, &Action)> {
        self.entries
            .iter()
            .enumerate()
            .rev()
            .flat_map(|(i, e)| e.undo.iter().map(move |a| (i, a)))
            .collect()
    }
}

pub struct Store {
    root: PathBuf,
}

impl Store {
    /// `$DROIDSTATE_HOME/snapshots`, else the OS's local data directory.
    pub fn open_default() -> Result<Self> {
        let root = match std::env::var_os("DROIDSTATE_HOME") {
            Some(h) => PathBuf::from(h),
            None => dirs::data_local_dir()
                .context("cannot find a local data directory; set DROIDSTATE_HOME")?
                .join("droidstate"),
        };
        Ok(Self::at(root.join("snapshots")))
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn dir(&self, device: &DeviceInfo) -> PathBuf {
        self.root.join(device.storage_key())
    }

    pub fn create(&self, device: &DeviceInfo, profile: &str) -> Result<Snapshot> {
        let dir = self.dir(device);
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("cannot create {}", dir.display()))?;
        let (stamp, created) = now_stamps();
        let mut id = stamp.clone();
        let mut n = 1;
        while dir.join(format!("{id}.json")).exists() {
            n += 1;
            id = format!("{stamp}-{n}");
        }
        Ok(Snapshot {
            id,
            created,
            device: device.clone(),
            profile: profile.to_string(),
            entries: Vec::new(),
            undone: false,
        })
    }

    pub fn save(&self, snap: &Snapshot) -> Result<()> {
        let dir = self.dir(&snap.device);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.json", snap.id));
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(snap)?)?;
        std::fs::rename(&tmp, &path)
            .with_context(|| format!("cannot write snapshot {}", path.display()))?;
        Ok(())
    }

    /// All snapshots for a device, oldest first. Snapshots from droidstate
    /// 0.3 and older were keyed by the hardware serial alone and are
    /// included too; each one is still saved back where it came from,
    /// because its recorded device has no `android_id`.
    pub fn list(&self, device: &DeviceInfo) -> Result<Vec<Snapshot>> {
        let mut dirs = vec![self.dir(device)];
        let legacy = self.root.join(device.legacy_storage_key());
        if !dirs.contains(&legacy) {
            dirs.push(legacy);
        }
        let mut out = Vec::new();
        for dir in dirs {
            self.read_dir_into(&dir, &mut out)?;
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    fn read_dir_into(&self, dir: &Path, out: &mut Vec<Snapshot>) -> Result<()> {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return Ok(());
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "json") {
                let text = std::fs::read(&p)?;
                let snap: Snapshot = serde_json::from_slice(&text)
                    .with_context(|| format!("corrupt snapshot {}", p.display()))?;
                out.push(snap);
            }
        }
        Ok(())
    }

    /// The newest snapshot that still has something to undo.
    pub fn latest_active(&self, device: &DeviceInfo) -> Result<Option<Snapshot>> {
        Ok(self
            .list(device)?
            .into_iter()
            .rev()
            .find(|s| !s.undone && !s.entries.is_empty()))
    }
}

/// (`20261129-103005`, `2026-11-29 10:30:05 UTC`)
fn now_stamps() -> (String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, mo, d) = civil_from_days((secs / 86_400) as i64);
    let rem = secs % 86_400;
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    (
        format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}"),
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC"),
    )
}

/// Days since 1970-01-01 to a (year, month, day) civil date.
/// Howard Hinnant's algorithm.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_786), (2026, 11, 29));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }

    #[test]
    fn round_trip_and_ordering() {
        let dir = std::env::temp_dir().join(format!("droidstate-snap-{}", std::process::id()));
        let store = Store::at(&dir);
        let dev = DeviceInfo {
            serial: "192.168.1.5:5555".into(),
            hardware_serial: "ABC123".into(),
            ..Default::default()
        };
        let mut a = store.create(&dev, "a.toml").unwrap();
        a.entries.push(Entry {
            summary: "disable x".into(),
            undo: vec![Action::Enable {
                package: "x".into(),
            }],
        });
        a.entries.push(Entry {
            summary: "remove y".into(),
            undo: vec![
                Action::RestoreForUser {
                    package: "y".into(),
                },
                Action::Disable {
                    package: "y".into(),
                },
            ],
        });
        store.save(&a).unwrap();
        let b = store.create(&dev, "b.toml").unwrap();
        assert_ne!(a.id, b.id, "same-second snapshots get distinct ids");
        store.save(&b).unwrap(); // empty: not "active"

        let latest = store.latest_active(&dev).unwrap().unwrap();
        assert_eq!(latest.id, a.id);
        let order: Vec<String> = latest
            .undo_actions()
            .iter()
            .map(|(_, a)| a.describe())
            .collect();
        assert_eq!(order, vec!["restore y", "disable y", "enable x"]);
        assert!(
            dir.join("ABC123").is_dir(),
            "keyed by hardware serial, not ip:port"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn devices_sharing_a_serial_keep_separate_snapshots() {
        let dir = std::env::temp_dir().join(format!("droidstate-twins-{}", std::process::id()));
        let store = Store::at(&dir);
        let twin = |serial: &str, id: &str| DeviceInfo {
            serial: serial.into(),
            hardware_serial: "0123456789ABCDEF".into(),
            android_id: id.into(),
            ..Default::default()
        };
        let (a, b) = (
            twin("emulator-5554", "db11a20d4e29845f"),
            twin("emulator-5556", "8006559aa6812fdd"),
        );
        let mut sa = store.create(&a, "a.toml").unwrap();
        sa.entries.push(Entry {
            summary: "x".into(),
            undo: vec![Action::Enable {
                package: "x".into(),
            }],
        });
        store.save(&sa).unwrap();
        assert!(
            store.latest_active(&b).unwrap().is_none(),
            "b must not see a's snapshot"
        );
        assert_eq!(store.latest_active(&a).unwrap().unwrap().id, sa.id);

        // A 0.3 snapshot (serial-only key, no android_id) is still found,
        // and saving it writes it back to the old folder.
        let old = DeviceInfo {
            android_id: String::new(),
            ..a.clone()
        };
        let mut legacy = store.create(&old, "old.toml").unwrap();
        legacy.id = "20250101-000000".into();
        legacy.entries = sa.entries.clone();
        store.save(&legacy).unwrap();
        let mine = store.list(&a).unwrap();
        assert_eq!(mine.len(), 2);
        legacy.undone = true;
        store.save(&legacy).unwrap();
        assert!(
            dir.join("0123456789ABCDEF")
                .join("20250101-000000.json")
                .is_file()
        );
        assert_eq!(
            store.list(&a).unwrap().len(),
            2,
            "no copy in the new folder"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
