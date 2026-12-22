//! `SEEN.TXT`: the scenario archive.
//!
//! The file starts with a table of 10 000 `(offset, length)` pairs, one per
//! scenario number; a zero offset marks an absent scenario. Loose
//! `SEENnnnn.TXT` files next to the archive override its entries (patches
//! and translations ship them this way).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context, Result, anyhow};

use crate::compression::{self, Xor2Key};
use crate::nls::Nls;
use crate::scenario::{Header, Scenario};

const TOC_ENTRIES: usize = 10_000;

#[derive(Debug, Clone)]
enum Source {
    Packed { offset: usize, length: usize },
    Loose(PathBuf),
}

/// Where the second-level key came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    NotNeeded,
    Known,
    Derived,
    Missing,
}

#[derive(Debug)]
pub struct Archive {
    path: PathBuf,
    entries: BTreeMap<i32, Source>,
    cache: RefCell<HashMap<i32, Rc<Scenario>>>,
    xor2: Option<Xor2Key>,
    pub key_source: KeySource,
    pub nls: Nls,
}

impl Archive {
    /// Opens `SEEN.TXT` (it may be missing when only loose files exist).
    pub fn open(path: &Path, regname: &str, nls: Nls) -> Result<Self> {
        Self::open_with_loose_dirs(path, &[], regname, nls)
    }

    /// Opens `SEEN.TXT` and overlays loose `SEENnnnn.TXT` (or `.CHS`) files
    /// from both `path.parent()` and any additional configured `#FOLDNAME.TXT`
    /// directories (later directories override earlier ones and packed entries).
    pub fn open_with_loose_dirs(
        path: &Path,
        extra_loose_dirs: &[PathBuf],
        regname: &str,
        nls: Nls,
    ) -> Result<Self> {
        let mut entries = BTreeMap::new();
        if game_fs::is_file(path) {
            let file_len = game_fs::file_len(path)
                .with_context(|| format!("failed to stat {}", path.display()))?
                as usize;
            let toc_len = TOC_ENTRIES * 8;
            if file_len >= toc_len {
                let toc = game_fs::read_range(path, 0, toc_len)
                    .with_context(|| format!("failed to read TOC of {}", path.display()))?;
                if toc.len() >= toc_len {
                    for index in 0..TOC_ENTRIES {
                        let at = index * 8;
                        let offset =
                            u32::from_le_bytes(toc[at..at + 4].try_into().expect("4")) as usize;
                        let length =
                            u32::from_le_bytes(toc[at + 4..at + 8].try_into().expect("4")) as usize;
                        if offset != 0 && offset.saturating_add(length) <= file_len {
                            entries.insert(index as i32, Source::Packed { offset, length });
                        }
                    }
                }
            }
        }
        let loose_ext = if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("chs"))
        {
            ".CHS"
        } else {
            ".TXT"
        };
        let mut scan_dirs: Vec<PathBuf> = Vec::new();
        if let Some(directory) = path.parent() {
            scan_dirs.push(directory.to_path_buf());
        }
        for dir in extra_loose_dirs {
            if !scan_dirs.iter().any(|existing| existing == dir) {
                scan_dirs.push(dir.clone());
            }
        }
        for directory in scan_dirs {
            if let Ok(listing) = game_fs::read_dir(&directory) {
                for entry in listing.flatten() {
                    let name = entry.file_name().to_string_lossy().to_ascii_uppercase();
                    if name.len() == 12
                        && name.starts_with("SEEN")
                        && name.ends_with(loose_ext)
                        && name[4..8].bytes().all(|b| b.is_ascii_digit())
                    {
                        let number: i32 = name[4..8].parse().expect("digits");
                        entries.insert(number, Source::Loose(entry.path()));
                    }
                }
            }
        }
        if entries.is_empty() {
            anyhow::bail!("reallive: no scenarios found at {}", path.display());
        }
        let mut archive = Self {
            path: path.to_path_buf(),
            entries,
            cache: RefCell::new(HashMap::new()),
            xor2: None,
            key_source: KeySource::NotNeeded,
            nls,
        };
        archive.select_xor2_key(regname);
        Ok(archive)
    }

    fn raw_head(&self, number: i32, max_bytes: usize) -> Result<Vec<u8>> {
        match self
            .entries
            .get(&number)
            .ok_or_else(|| anyhow!("reallive: SEEN{number:04} does not exist"))?
        {
            Source::Packed { offset, length } => {
                game_fs::read_range(&self.path, *offset as u64, (*length).min(max_bytes))
                    .with_context(|| format!("failed to read header of SEEN{number:04}"))
            }
            Source::Loose(path) => game_fs::read_range(path, 0, max_bytes)
                .with_context(|| format!("failed to read header of {}", path.display())),
        }
    }

    fn select_xor2_key(&mut self, regname: &str) {
        let needs = self.entries.keys().take(8).any(|&number| {
            self.raw_head(number, 8).ok().is_some_and(|head| {
                head.len() >= 8
                    && i32::from_le_bytes(head[0..4].try_into().expect("4"))
                        == crate::scenario::HEADER_SIZE as i32
                    && matches!(
                        i32::from_le_bytes(head[4..8].try_into().expect("4")),
                        110002 | 1110002
                    )
            })
        });
        if !needs {
            return;
        }
        if let Some(key) = compression::known_xor2_key(regname) {
            self.xor2 = Some(key);
            self.key_source = KeySource::Known;
            return;
        }
        // Prefer larger scenarios first so short stub scenarios do not starve
        // the initial bounded sample, and validate the derived key by parsing
        // sampled scenarios before accepting it.
        let mut all_numbers: Vec<i32> = self.entries.keys().copied().collect();
        all_numbers.sort_by_key(|&number| {
            let approx_len = match self.entries.get(&number) {
                Some(Source::Packed { length, .. }) => *length,
                Some(Source::Loose(path)) => game_fs::file_len(path).unwrap_or(0) as usize,
                None => 0,
            };
            std::cmp::Reverse(approx_len)
        });

        let validate = |key: &Xor2Key, numbers: &[i32]| -> bool {
            let mut checked = 0usize;
            for &number in numbers {
                if checked >= 4 {
                    break;
                }
                let Ok(data) = self.raw(number) else {
                    continue;
                };
                let Ok(header) = Header::parse(&data) else {
                    continue;
                };
                if !header.uses_xor2 || header.code_len() < 513 {
                    continue;
                }
                if Scenario::parse(number, &data, Some(key), self.nls).is_err() {
                    return false;
                }
                checked += 1;
            }
            checked > 0
        };

        let derive_from = |numbers: &[i32]| -> Option<Xor2Key> {
            let codes: Vec<Vec<u8>> = numbers
                .iter()
                .filter_map(|&number| {
                    let data = self.raw(number).ok()?;
                    Header::parse(&data).ok()?.decompress(&data).ok()
                })
                .collect();
            compression::derive_xor2_key(&codes)
        };

        let initial_count = all_numbers.len().min(16);
        let initial_key = derive_from(&all_numbers[..initial_count]);
        let derived = match initial_key {
            Some(key) if validate(&key, &all_numbers[..initial_count]) => Some(key),
            fallback if all_numbers.len() > initial_count => derive_from(&all_numbers)
                .filter(|key| validate(key, &all_numbers))
                .or(fallback),
            fallback => fallback,
        };
        match derived {
            Some(key) => {
                self.xor2 = Some(key);
                self.key_source = KeySource::Derived;
            }
            None => self.key_source = KeySource::Missing,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn xor2_key(&self) -> Option<&Xor2Key> {
        self.xor2.as_ref()
    }

    pub fn numbers(&self) -> impl Iterator<Item = i32> + '_ {
        self.entries.keys().copied()
    }

    pub fn contains(&self, number: i32) -> bool {
        self.entries.contains_key(&number)
    }

    pub fn first(&self) -> Option<i32> {
        self.entries.keys().next().copied()
    }

    /// The raw (still compressed) scenario file.
    pub fn raw(&self, number: i32) -> Result<Vec<u8>> {
        match self
            .entries
            .get(&number)
            .ok_or_else(|| anyhow!("reallive: SEEN{number:04} does not exist"))?
        {
            Source::Packed { offset, length } => {
                game_fs::read_range(&self.path, *offset as u64, *length)
                    .with_context(|| format!("failed to read SEEN{number:04}"))
            }
            Source::Loose(path) => {
                game_fs::read(path).with_context(|| format!("failed to read {}", path.display()))
            }
        }
    }

    pub fn scenario(&self, number: i32) -> Result<Rc<Scenario>> {
        if let Some(scenario) = self.cache.borrow().get(&number) {
            return Ok(scenario.clone());
        }
        let data = self.raw(number)?;
        let scenario = Rc::new(Scenario::parse(
            number,
            &data,
            self.xor2.as_ref(),
            self.nls,
        )?);
        self.cache.borrow_mut().insert(number, scenario.clone());
        Ok(scenario)
    }

    /// The encoding named by RLdev metadata in sampled scenarios.
    pub fn probable_encoding(&self) -> Option<Nls> {
        self.entries.keys().take(16).find_map(|&number| {
            let head = self.raw_head(number, 4096).ok()?;
            let header = match Header::parse(&head) {
                Ok(h) => h,
                Err(_) => Header::parse(&self.raw(number).ok()?).ok()?,
            };
            header.rldev_encoding.filter(|nls| *nls != Nls::Sjis)
        })
    }
}

/// Assembles a `SEEN.TXT` archive (tests and tools).
pub fn build(scenarios: &[(i32, Vec<u8>)]) -> Vec<u8> {
    let mut out = vec![0u8; TOC_ENTRIES * 8];
    for (number, data) in scenarios {
        let offset = out.len() as u32;
        let at = *number as usize * 8;
        out[at..at + 4].copy_from_slice(&offset.to_le_bytes());
        out[at + 4..at + 8].copy_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key recovered statistically decodes the installed game exactly
    /// like its known key (so unknown games work without a table entry).
    #[test]
    fn derived_key_matches_known_key() {
        let Some(root) = std::env::var_os("REALLIVE_TEST_GAME") else {
            return;
        };
        let root = Path::new(&root);
        let Some(seen) = game_fs::read_dir(root)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("seen.txt"))
            })
        else {
            return;
        };
        let ini = game_fs::read_dir(root)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("gameexe.ini"))
            })
            .unwrap();
        let gameexe = crate::Gameexe::open(&ini, Nls::Sjis).unwrap();
        let regname = gameexe.str("REGNAME").unwrap_or("").to_owned();
        let archive = Archive::open(&seen, &regname, Nls::Sjis).unwrap();
        let Some(known) = compression::known_xor2_key(&regname) else {
            return;
        };
        let codes: Vec<Vec<u8>> = archive
            .entries
            .keys()
            .filter_map(|&number| {
                let data = archive.raw(number).ok()?;
                Header::parse(&data).ok()?.decompress(&data).ok()
            })
            .collect();
        let derived = compression::derive_xor2_key(&codes).expect("a key");
        for code in &codes {
            let (mut a, mut b) = (code.clone(), code.clone());
            known.apply(&mut a);
            derived.apply(&mut b);
            assert!(a == b, "derived key decodes differently");
        }
    }

    #[test]
    fn loose_files_in_extra_foldname_dir_override_root_archive() {
        let dir = std::env::temp_dir().join(format!("reallive-loose-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("TXT")).unwrap();
        let packed_scene = crate::scenario::build(&[0x00], &[], &[]);
        let loose_scene = crate::scenario::build(&[0x00, 0x00], &[], &[]);
        let seen_path = dir.join("SEEN.TXT");
        std::fs::write(&seen_path, build(&[(500, packed_scene.clone())])).unwrap();
        std::fs::write(dir.join("TXT/SEEN0500.TXT"), &loose_scene).unwrap();

        let without_extra = Archive::open(&seen_path, "", Nls::Sjis).unwrap();
        assert_eq!(without_extra.raw(500).unwrap(), packed_scene);

        let with_extra =
            Archive::open_with_loose_dirs(&seen_path, &[dir.join("TXT")], "", Nls::Gbk).unwrap();
        assert_eq!(with_extra.raw(500).unwrap(), loose_scene);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
