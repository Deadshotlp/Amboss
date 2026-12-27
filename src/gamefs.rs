//! Spiel-Dateisystem: VPK-Archive + lose Ordner (wie die Source-Engine sie einbindet).

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const VPK_SIG: u32 = 0x55aa1234;
const IN_DIR: u16 = 0x7fff;

#[derive(Debug, Clone)]
struct VpkEntry {
    archive: u16,
    offset: u32,
    length: u32,
    preload: Vec<u8>,
}

#[derive(Debug)]
pub struct Vpk {
    dir_path: PathBuf,
    data_start: u64,
    entries: HashMap<String, VpkEntry>,
}

fn rd_u16(b: &[u8], p: &mut usize) -> Option<u16> {
    let v = u16::from_le_bytes(b.get(*p..*p + 2)?.try_into().ok()?);
    *p += 2;
    Some(v)
}

fn rd_u32(b: &[u8], p: &mut usize) -> Option<u32> {
    let v = u32::from_le_bytes(b.get(*p..*p + 4)?.try_into().ok()?);
    *p += 4;
    Some(v)
}

fn rd_cstr(b: &[u8], p: &mut usize) -> Option<String> {
    let end = b[*p..].iter().position(|&c| c == 0)? + *p;
    let s = String::from_utf8_lossy(&b[*p..end]).to_string();
    *p = end + 1;
    Some(s)
}

impl Vpk {
    pub fn open(dir_path: &Path) -> Result<Vpk, String> {
        let data = std::fs::read(dir_path).map_err(|e| format!("{}: {e}", dir_path.display()))?;
        Self::parse(dir_path.to_path_buf(), &data).ok_or_else(|| format!("{}: ungültige VPK", dir_path.display()))
    }

    fn parse(dir_path: PathBuf, b: &[u8]) -> Option<Vpk> {
        let mut p = 0;
        if rd_u32(b, &mut p)? != VPK_SIG {
            return None;
        }
        let version = rd_u32(b, &mut p)?;
        let tree_size = rd_u32(b, &mut p)?;
        if version == 2 {
            p += 16;
        } else if version != 1 {
            return None;
        }
        let header = p;
        let mut entries = HashMap::new();
        loop {
            let ext = rd_cstr(b, &mut p)?;
            if ext.is_empty() {
                break;
            }
            loop {
                let path = rd_cstr(b, &mut p)?;
                if path.is_empty() {
                    break;
                }
                loop {
                    let name = rd_cstr(b, &mut p)?;
                    if name.is_empty() {
                        break;
                    }
                    let _crc = rd_u32(b, &mut p)?;
                    let preload_len = rd_u16(b, &mut p)? as usize;
                    let archive = rd_u16(b, &mut p)?;
                    let offset = rd_u32(b, &mut p)?;
                    let length = rd_u32(b, &mut p)?;
                    let _term = rd_u16(b, &mut p)?;
                    let preload = b.get(p..p + preload_len)?.to_vec();
                    p += preload_len;
                    let mut full = String::new();
                    if path != " " {
                        full.push_str(&path);
                        full.push('/');
                    }
                    full.push_str(&name);
                    if ext != " " {
                        full.push('.');
                        full.push_str(&ext);
                    }
                    entries.insert(full.to_ascii_lowercase(), VpkEntry { archive, offset, length, preload });
                }
            }
        }
        Some(Vpk { dir_path, data_start: (header as u64) + tree_size as u64, entries })
    }

    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        let e = self.entries.get(path)?;
        let mut out = e.preload.clone();
        if e.length > 0 {
            let (file, offset) = if e.archive == IN_DIR {
                (self.dir_path.clone(), self.data_start + e.offset as u64)
            } else {
                let s = self.dir_path.to_string_lossy();
                let base = s.strip_suffix("_dir.vpk").unwrap_or(&s);
                (PathBuf::from(format!("{base}_{:03}.vpk", e.archive)), e.offset as u64)
            };
            let mut f = File::open(file).ok()?;
            f.seek(SeekFrom::Start(offset)).ok()?;
            let start = out.len();
            out.resize(start + e.length as usize, 0);
            f.read_exact(&mut out[start..]).ok()?;
        }
        Some(out)
    }

    pub fn files(&self) -> impl Iterator<Item = &String> {
        self.entries.keys()
    }
}

#[derive(Default)]
pub struct GameFs {
    pub dirs: Vec<PathBuf>,
    pub vpks: Vec<Vpk>,
    pub gmas: Vec<Gma>,
    pub messages: Vec<String>,
    /// lose Addon-Ordner (garrysmod/addons/<name>) – gehören nicht zum Spiel selbst
    pub addon_dirs: Vec<PathBuf>,
    /// Ordner mit mitgelieferten Spielinhalten (z. B. GarrysMod/sourceengine) – nicht mit in die BSP packen
    stock_dirs: Vec<PathBuf>,
    /// schon eingebundene VPKs (nicht doppelt öffnen)
    pub vpk_paths: Vec<PathBuf>,
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// VPKs aus den Suchpfaden der gameinfo.txt eines Spielordners. `|all_source_engine_paths|` und
/// relative Pfade beziehen sich auf den Ordner über dem Spielordner, `|gameinfo_path|` auf den
/// Spielordner selbst; aus „x.vpk“ wird die Verzeichnisdatei „x_dir.vpk“.
pub fn gameinfo_vpks(game_dir: &Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(game_dir.join("gameinfo.txt")) else { return Vec::new() };
    let root = game_dir.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("");
        let parts: Vec<&str> = line.split(|c: char| c.is_whitespace() || c == '"').filter(|s| !s.is_empty()).collect();
        let Some(v) = parts.get(1) else { continue };
        if !v.to_ascii_lowercase().ends_with(".vpk") {
            continue;
        }
        let v = v.replace('\\', "/");
        let p = if let Some(r) = v.strip_prefix("|all_source_engine_paths|") {
            root.join(r)
        } else if let Some(r) = v.strip_prefix("|gameinfo_path|") {
            game_dir.join(r)
        } else {
            root.join(&v)
        };
        let s = p.to_string_lossy().to_string();
        let dir = if s.to_ascii_lowercase().ends_with("_dir.vpk") { p } else { PathBuf::from(format!("{}_dir.vpk", &s[..s.len() - 4])) };
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}

/// Ordner (keine VPKs) aus den Spiel-Suchpfaden der gameinfo.txt, z. B.
/// `game |all_source_engine_paths|sourceengine`. Platzhalter (`addons/*`), der Spielordner selbst
/// und Programm-Ordner (`gamebin`, `platform`) werden übersprungen.
pub fn gameinfo_dirs(game_dir: &Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(game_dir.join("gameinfo.txt")) else { return Vec::new() };
    let root = game_dir.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("");
        let parts: Vec<&str> = line.split(|c: char| c.is_whitespace() || c == '"').filter(|s| !s.is_empty()).collect();
        let (Some(k), Some(v)) = (parts.first(), parts.get(1)) else { continue };
        let k = k.to_ascii_lowercase();
        if !k.split('+').any(|x| x == "game") || v.to_ascii_lowercase().ends_with(".vpk") || v.contains('*') {
            continue;
        }
        let v = v.replace('\\', "/");
        let p = if let Some(r) = v.strip_prefix("|all_source_engine_paths|") {
            root.join(r)
        } else if let Some(r) = v.strip_prefix("|gameinfo_path|") {
            game_dir.join(r)
        } else {
            root.join(&v)
        };
        let p = PathBuf::from(p.to_string_lossy().trim_end_matches(['/', '.']).to_string());
        if p.is_dir() && !same_file(&p, game_dir) && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Woher eine Datei stammt
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum AssetSource {
    /// Spiel selbst (VPKs, garrysmod-Ordner, eingebundene Spiele)
    Game,
    /// lose im Spielordner (eigene Inhalte, die gepackt werden müssen)
    Loose(PathBuf),
    /// Addon (Workshop-.gma oder addons/<name>-Ordner)
    Addon { name: String, workshop_id: Option<u64>, file: PathBuf },
}

/// Garry's-Mod-Addon-Archiv (.gma, z. B. Workshop-Inhalte)
#[derive(Debug)]
pub struct Gma {
    path: PathBuf,
    entries: HashMap<String, (u64, u64)>,
    /// Titel aus dem GMA-Kopf
    pub name: String,
    /// Workshop-ID aus dem Pfad (…/workshop/content/4000/<id>/…, cache/workshop/<id>.gma, name_<id>.gma)
    pub workshop_id: Option<u64>,
}

impl Gma {
    /// Liest nur den Kopf mit dem Inhaltsverzeichnis (nicht die ganze, oft riesige Datei)
    pub fn open(path: &Path) -> Result<Gma, String> {
        let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let total = f.metadata().map(|m| m.len()).unwrap_or(0);
        let mut buf = Vec::new();
        let mut want: u64 = 256 * 1024;
        loop {
            let target = want.min(total) as usize;
            if buf.len() < target {
                let start = buf.len();
                buf.resize(target, 0);
                f.read_exact(&mut buf[start..]).map_err(|e| format!("{}: {e}", path.display()))?;
            }
            if let Some(mut g) = Self::parse(path.to_path_buf(), &buf) {
                g.workshop_id = workshop_id_of(path);
                return Ok(g);
            }
            if target as u64 >= total {
                return Err(format!("{}: ungültige GMA", path.display()));
            }
            want *= 4;
        }
    }

    fn parse(path: PathBuf, b: &[u8]) -> Option<Gma> {
        if b.get(0..4)? != b"GMAD" {
            return None;
        }
        let version = *b.get(4)?;
        let mut p = 5 + 8 + 8; // Version, SteamID, Zeitstempel
        if version > 1 {
            while rd_cstr(b, &mut p)? != "" {}
        }
        let name = rd_cstr(b, &mut p)?.to_string();
        for _ in 0..2 {
            rd_cstr(b, &mut p)?; // Beschreibung, Autor
        }
        p += 4; // Addon-Version
        let mut files: Vec<(String, u64)> = Vec::new();
        loop {
            let num = rd_u32(b, &mut p)?;
            if num == 0 {
                break;
            }
            let name = rd_cstr(b, &mut p)?.replace('\\', "/").to_ascii_lowercase();
            let size = u64::from_le_bytes(b.get(p..p + 8)?.try_into().ok()?);
            p += 8 + 4; // Größe + CRC
            files.push((name, size));
        }
        let mut offset = p as u64;
        let mut entries = HashMap::new();
        for (name, size) in files {
            entries.insert(name, (offset, size));
            offset += size;
        }
        Some(Gma { path, entries, name, workshop_id: None })
    }

    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        let (off, size) = *self.entries.get(path)?;
        let mut f = File::open(&self.path).ok()?;
        f.seek(SeekFrom::Start(off)).ok()?;
        let mut out = vec![0u8; size as usize];
        f.read_exact(&mut out).ok()?;
        Some(out)
    }
}

/// Workshop-ID aus dem Dateipfad einer .gma
pub fn workshop_id_of(path: &Path) -> Option<u64> {
    let comps: Vec<String> = path.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect();
    // …/workshop/content/4000/<id>/datei.gma
    if let Some(i) = comps.iter().position(|c| c == "4000") {
        if let Some(id) = comps.get(i + 1).and_then(|c| c.parse::<u64>().ok()) {
            return Some(id);
        }
    }
    // cache/workshop/<id>.gma oder name_<id>.gma
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let digits: String = stem.chars().rev().take_while(|c| c.is_ascii_digit()).collect::<Vec<_>>().into_iter().rev().collect();
    if digits.len() >= 6 {
        return digits.parse().ok();
    }
    None
}

impl GameFs {
    /// Woher stammt die Datei (gleiche Reihenfolge wie `read`)?
    pub fn source_of(&self, path: &str) -> Option<AssetSource> {
        let p = path.replace('\\', "/").to_ascii_lowercase();
        for d in &self.dirs {
            let f = d.join(&p);
            if f.is_file() || read_case_insensitive_exists(d, &p) {
                if let Some(ad) = self.addon_dirs.iter().find(|a| *a == d) {
                    let name = ad.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    return Some(AssetSource::Addon { workshop_id: workshop_id_of(ad), name, file: ad.clone() });
                }
                return Some(if self.stock_dirs.contains(d) || self.vpks.iter().any(|v| v.entries.contains_key(&p)) { AssetSource::Game } else { AssetSource::Loose(f) });
            }
        }
        if self.vpks.iter().any(|v| v.entries.contains_key(&p)) {
            return Some(AssetSource::Game);
        }
        self.gmas.iter().find(|g| g.entries.contains_key(&p)).map(|g| AssetSource::Addon { name: g.name.clone(), workshop_id: g.workshop_id, file: g.path.clone() })
    }

    /// Baut das Dateisystem für Garry's Mod auf (garrysmod-Ordner, HL2-VPKs, Addons, mount.cfg).
    pub fn for_gmod(game_dir: &Path) -> GameFs {
        Self::for_gmod_opts(game_dir, true)
    }

    /// `addons = false`: nur Spiel-VPKs und lose Ordner (schnell), ohne Workshop-/Addon-Archive
    pub fn for_gmod_opts(game_dir: &Path, addons: bool) -> GameFs {
        let mut fs = GameFs::default();
        if !game_dir.is_dir() {
            fs.messages.push(format!("Spielordner nicht gefunden: {}", game_dir.display()));
            return fs;
        }
        let root = game_dir.parent().map(Path::to_path_buf).unwrap_or_default();
        fs.add_dir(game_dir);
        // alle VPKs im Spielordner (garrysmod_dir.vpk, hl2_textures_dir.vpk, … – auch für andere Source-Spiele)
        if let Ok(rd) = std::fs::read_dir(game_dir) {
            let mut v: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().to_ascii_lowercase().ends_with("_dir.vpk")).collect();
            v.sort();
            for p in v {
                fs.add_vpk(&p);
            }
        }
        // Workshop-/Addon-Archive (.gma)
        let mut gma_dirs = vec![game_dir.join("addons"), game_dir.join("cache/workshop")];
        if let Some(steamapps) = game_dir.ancestors().find(|a| a.file_name().is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))) {
            gma_dirs.push(steamapps.join("workshop/content/4000"));
        }
        for d in gma_dirs.into_iter().filter(|_| addons) {
            walk(&d, &mut |p| {
                if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("gma")) {
                    match Gma::open(p) {
                        Ok(g) => fs.gmas.push(g),
                        Err(e) => fs.messages.push(e),
                    }
                }
            });
        }
        // Legacy-Addons (garrysmod/addons/<name>/materials)
        if let Ok(rd) = std::fs::read_dir(game_dir.join("addons")).map_err(|_| ()).and_then(|rd| if addons { Ok(rd) } else { Err(()) }) {
            for e in rd.flatten() {
                if e.path().is_dir() {
                    fs.add_dir(&e.path());
                    fs.addon_dirs.push(e.path());
                }
            }
        }
        fs.add_dir(&game_dir.join("download"));
        // Suchpfade aus gameinfo.txt (z. B. "|all_source_engine_paths|sourceengine/hl2_textures.vpk") –
        // so passt Amboss sich an, wenn ein Spiel-Update die Inhalte anders ablegt
        for p in gameinfo_vpks(game_dir) {
            fs.add_vpk(&p);
        }
        let se = root.join("sourceengine");
        for v in ["hl2_textures_dir.vpk", "hl2_misc_dir.vpk"] {
            fs.add_vpk(&se.join(v));
        }
        // weitere Inhalts-VPKs dort (Namen können sich mit einem Spiel-Update ändern)
        if let Ok(rd) = std::fs::read_dir(&se) {
            let mut v: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().to_ascii_lowercase().ends_with("_dir.vpk")).collect();
            v.sort();
            for p in v {
                fs.add_vpk(&p);
            }
        }
        // lose Dateien in GarrysMod/sourceengine (z. B. Props aus Counter-Strike: Source, die GMod
        // mitliefert) und Ordner-Suchpfade aus gameinfo.txt – Hammer findet sie dort auch
        for d in gameinfo_dirs(game_dir).into_iter().chain([se.clone()]) {
            if !fs.dirs.iter().any(|x| same_file(x, &d)) {
                fs.add_dir(&d);
                if !d.starts_with(game_dir) {
                    fs.stock_dirs.push(d);
                }
            }
        }
        // Andere Source-Spiele (z. B. Source SDK Base 2013): Basis-Ordner "hl2" mit einbinden
        let hl2 = root.join("hl2");
        if hl2.is_dir() && hl2 != game_dir {
            if !fs.dirs.contains(&hl2) {
                fs.add_dir(&hl2);
            }
            if let Ok(rd) = std::fs::read_dir(&hl2) {
                for e in rd.flatten() {
                    if e.file_name().to_string_lossy().to_ascii_lowercase().ends_with("_dir.vpk") {
                        fs.add_vpk(&e.path());
                    }
                }
            }
        }
        // Eingebundene Spiele (cfg/mount.cfg), z. B. Counter-Strike: Source
        if let Ok(src) = std::fs::read_to_string(game_dir.join("cfg/mount.cfg")) {
            if let Ok(blocks) = crate::keyvalues::parse(&src) {
                for b in blocks {
                    for (_, path) in b.pairs() {
                        let p = PathBuf::from(path);
                        if p.is_dir() {
                            fs.add_dir(&p);
                            if let Ok(rd) = std::fs::read_dir(&p) {
                                for e in rd.flatten() {
                                    let n = e.file_name().to_string_lossy().to_ascii_lowercase();
                                    if n.ends_with("_dir.vpk") {
                                        fs.add_vpk(&e.path());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        fs
    }

    pub fn add_dir(&mut self, p: &Path) {
        if p.is_dir() {
            self.dirs.push(p.to_path_buf());
        }
    }

    pub fn add_vpk(&mut self, p: &Path) {
        if !p.is_file() || self.vpk_paths.iter().any(|q| same_file(q, p)) {
            return;
        }
        self.vpk_paths.push(p.to_path_buf());
        match Vpk::open(p) {
            Ok(v) => self.vpks.push(v),
            Err(e) => self.messages.push(e),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty() && self.vpks.is_empty() && self.gmas.is_empty()
    }

    /// Datei, die nur lose im Spielordner liegt (nicht in VPK/GMA) → eigener Inhalt, der gepackt werden muss
    #[allow(dead_code)]
    pub fn loose_only(&self, path: &str) -> Option<PathBuf> {
        let p = path.replace('\\', "/").to_ascii_lowercase();
        if self.vpks.iter().any(|v| v.entries.contains_key(&p)) || self.gmas.iter().any(|g| g.entries.contains_key(&p)) {
            return None;
        }
        // Reihenfolge der Suchpfade: liegt die Datei zuerst in einem Spielinhalte-Ordner, ist sie kein eigener Inhalt
        self.dirs.iter().find(|d| d.join(&p).is_file()).filter(|d| !self.stock_dirs.contains(d)).map(|d| d.join(&p))
    }

    /// Alle Dateien in Archiven (VPK + GMA)
    pub fn archive_files(&self) -> impl Iterator<Item = &String> {
        self.vpks.iter().flat_map(|v| v.files()).chain(self.gmas.iter().flat_map(|g| g.entries.keys()))
    }

    /// Datei lesen (Pfad relativ, z. B. "materials/dev/graygrid.vmt")
    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        let p = path.replace('\\', "/").to_ascii_lowercase();
        for d in &self.dirs {
            let f = d.join(&p);
            if let Ok(b) = std::fs::read(&f) {
                return Some(b);
            }
            // Groß-/Kleinschreibung auf Linux tolerieren
            if let Some(b) = read_case_insensitive(d, &p) {
                return Some(b);
            }
        }
        self.vpks.iter().find_map(|v| v.read(&p)).or_else(|| self.gmas.iter().find_map(|g| g.read(&p)))
    }

    pub fn exists(&self, path: &str) -> bool {
        let p = path.replace('\\', "/").to_ascii_lowercase();
        self.vpks.iter().any(|v| v.entries.contains_key(&p)) || self.gmas.iter().any(|g| g.entries.contains_key(&p)) || self.dirs.iter().any(|d| d.join(&p).is_file())
    }

    /// Alle Dateien unter einem Ordner mit einer der Endungen (relativ, kleingeschrieben)
    pub fn list_files(&self, prefix: &str, exts: &[&str]) -> Vec<String> {
        let mut set = std::collections::BTreeSet::new();
        let ok = |f: &str| exts.iter().any(|e| f.ends_with(e));
        for f in self.archive_files() {
            if f.starts_with(prefix) && ok(f) {
                set.insert(f.clone());
            }
        }
        for d in &self.dirs {
            let base = d.join(prefix);
            walk(&base, &mut |p| {
                if let Ok(rel) = p.strip_prefix(d) {
                    let s = rel.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
                    if ok(&s) {
                        set.insert(s);
                    }
                }
            });
        }
        set.into_iter().collect()
    }

    /// Alle Materialnamen (ohne "materials/" und ".vmt"), sortiert
    pub fn list_materials(&self) -> Vec<String> {
        let mut set = std::collections::BTreeSet::new();
        for f in self.archive_files() {
            if let Some(m) = f.strip_prefix("materials/").and_then(|s| s.strip_suffix(".vmt")) {
                set.insert(m.to_string());
            }
        }
        for d in &self.dirs {
            let base = d.join("materials");
            walk(&base, &mut |p| {
                if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("vmt")) {
                    if let Ok(rel) = p.strip_prefix(&base) {
                        let s = rel.with_extension("").to_string_lossy().replace('\\', "/").to_ascii_lowercase();
                        set.insert(s);
                    }
                }
            });
        }
        set.into_iter().collect()
    }
}

/// Anzeigename eines Spiels nach Ordner- bzw. VPK-Namen (sourceengine/hl2_misc → Half-Life 2)
fn game_label(name: &str) -> Option<&'static str> {
    let n = name.to_ascii_lowercase();
    let n = n.trim_end_matches("_dir");
    Some(match n {
        _ if n.starts_with("hl2mp") => "Half-Life 2: Deathmatch",
        _ if n.starts_with("hl2") => "Half-Life 2",
        _ if n.starts_with("garrysmod") => "Garry's Mod",
        _ if n.starts_with("episodic") || n.starts_with("ep1") => "Half-Life 2: Episode One",
        _ if n.starts_with("ep2") => "Half-Life 2: Episode Two",
        _ if n.starts_with("lostcoast") => "Half-Life 2: Lost Coast",
        _ if n.starts_with("cstrike") => "Counter-Strike: Source",
        _ if n.starts_with("tf") => "Team Fortress 2",
        _ if n.starts_with("portal2") => "Portal 2",
        _ if n.starts_with("portal") => "Portal",
        _ if n.starts_with("dod") => "Day of Defeat: Source",
        _ if n.starts_with("left4dead") => "Left 4 Dead",
        _ if n.starts_with("platform") => return None,
        _ => return None,
    })
}

/// Name eines VPKs im Modell-Browser: Spiel nach Dateiname (sourceengine/…), sonst nach Ordner
fn vpk_label(p: &Path) -> String {
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let dir = p.parent().and_then(|d| d.file_name()).and_then(|s| s.to_str()).unwrap_or("");
    game_label(stem).or_else(|| game_label(dir)).map(str::to_string).unwrap_or_else(|| if dir.is_empty() { stem.to_string() } else { dir.to_string() })
}

/// Modellpfade aus einer Spawnmenü-Liste (settings/spawnlist*/…txt, „TableToKeyValues“)
fn spawnlist_models(b: &crate::keyvalues::KvBlock, out: &mut Vec<String>) {
    for (k, v) in b.pairs() {
        if k.eq_ignore_ascii_case("model") {
            let mut m = v.trim().replace('\\', "/").to_ascii_lowercase();
            while m.contains("//") {
                m = m.replace("//", "/");
            }
            let m = if m.starts_with("models/") { m } else { format!("models/{m}") };
            if m.ends_with(".mdl") && !out.contains(&m) {
                out.push(m);
            }
        }
    }
    for c in b.blocks() {
        spawnlist_models(c, out);
    }
}

impl GameFs {
    /// Dateien eines Ordners unter `prefix` mit einer der Endungen (relativ, kleingeschrieben)
    fn list_in_dir(d: &Path, prefix: &str, exts: &[&str]) -> Vec<String> {
        let mut out = Vec::new();
        walk(&d.join(prefix), &mut |p| {
            if let Ok(rel) = p.strip_prefix(d) {
                let s = rel.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
                if exts.iter().any(|e| s.ends_with(e)) {
                    out.push(s);
                }
            }
        });
        out
    }

    /// Modelle nach Herkunft: zuerst die Spiele (Half-Life 2, Garry's Mod, eingebundene Spiele),
    /// dann lose Dateien, dann jedes Addon einzeln. Jede Gruppe sortiert, leere Gruppen fehlen.
    pub fn model_groups(&self) -> Vec<(String, Vec<String>)> {
        let mut games: Vec<(String, std::collections::BTreeSet<String>)> = Vec::new();
        let add = |list: &mut Vec<(String, std::collections::BTreeSet<String>)>, label: String, files: &mut dyn Iterator<Item = String>| {
            let i = match list.iter().position(|(l, _)| *l == label) {
                Some(i) => i,
                None => {
                    list.push((label, Default::default()));
                    list.len() - 1
                }
            };
            list[i].1.extend(files);
        };
        for v in &self.vpks {
            add(&mut games, vpk_label(&v.dir_path), &mut v.files().filter(|f| f.starts_with("models/") && f.ends_with(".mdl")).cloned());
        }
        let mut loose = Vec::new();
        for d in self.dirs.iter().filter(|d| !self.addon_dirs.contains(d)) {
            let name = d.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let label = if name.eq_ignore_ascii_case("sourceengine") { "Source Engine (sourceengine)".to_string() } else { crate::i18n::tr_dyn(&format!("Lose Dateien ({})", name)) };
            add(&mut loose, label, &mut Self::list_in_dir(d, "models/", &[".mdl"]).into_iter());
        }
        let mut addons = Vec::new();
        for g in &self.gmas {
            add(&mut addons, format!("Addon: {}", g.name), &mut g.entries.keys().filter(|f| f.starts_with("models/") && f.ends_with(".mdl")).cloned());
        }
        for d in &self.addon_dirs {
            let name = d.file_name().and_then(|s| s.to_str()).unwrap_or("?");
            add(&mut addons, format!("Addon: {name}"), &mut Self::list_in_dir(d, "models/", &[".mdl"]).into_iter());
        }
        // bekannte Spiele in fester Reihenfolge, Addons alphabetisch
        let rank = |l: &str| ["Half-Life 2", "Garry's Mod"].iter().position(|g| *g == l).unwrap_or(9);
        games.sort_by_key(|(l, _)| rank(l));
        addons.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        games.into_iter().chain(loose).chain(addons).filter(|(_, s)| !s.is_empty()).map(|(l, s)| (l, s.into_iter().collect())).collect()
    }

    /// Listen aus dem Spawnmenü von Garry's Mod (settings/spawnlist_default und eigene
    /// settings/spawnlist), z. B. „Construction Props“. Nur Modelle, die es wirklich gibt.
    pub fn spawnlists(&self) -> Vec<(String, Vec<String>)> {
        let mut files = self.list_files("settings/spawnlist_default/", &[".txt"]);
        files.extend(self.list_files("settings/spawnlist/", &[".txt"]));
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for f in files {
            let Some(src) = self.read(&f) else { continue };
            let Ok(blocks) = crate::keyvalues::parse(&String::from_utf8_lossy(&src)) else { continue };
            for b in &blocks {
                let mut models = Vec::new();
                spawnlist_models(b, &mut models);
                models.retain(|m| self.exists(m));
                if models.is_empty() {
                    continue;
                }
                let base = b.get("name").map(str::to_string).unwrap_or_else(|| f.rsplit('/').next().unwrap_or(&f).trim_end_matches(".txt").to_string());
                let mut name = base.clone();
                let mut k = 2;
                while out.iter().any(|(n, _)| *n == name) {
                    name = format!("{base} ({k})");
                    k += 1;
                }
                out.push((name, models));
            }
        }
        out
    }
}

fn walk(dir: &Path, f: &mut dyn FnMut(&Path)) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, f);
        } else {
            f(&p);
        }
    }
}

#[cfg(windows)]
fn read_case_insensitive(_d: &Path, _p: &str) -> Option<Vec<u8>> {
    None
}

#[cfg(not(windows))]
fn read_case_insensitive(d: &Path, p: &str) -> Option<Vec<u8>> {
    let mut cur = d.to_path_buf();
    for part in p.split('/') {
        let rd = std::fs::read_dir(&cur).ok()?;
        let found = rd.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(part))?;
        cur = found.path();
    }
    std::fs::read(cur).ok()
}

fn read_case_insensitive_exists(d: &Path, p: &str) -> bool {
    if cfg!(windows) {
        return false;
    }
    let mut cur = d.to_path_buf();
    for part in p.split('/') {
        let Ok(rd) = std::fs::read_dir(&cur) else { return false };
        match rd.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(part)) {
            Some(f) => cur = f.path(),
            None => return false,
        }
    }
    cur.is_file()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn model_groups_and_spawnlists() {
        let root = std::env::temp_dir().join(format!("amboss_mg_{}", std::process::id()));
        let gd = root.join("garrysmod");
        let se = root.join("sourceengine");
        std::fs::create_dir_all(gd.join("settings/spawnlist_default")).unwrap();
        std::fs::create_dir_all(gd.join("models/eigene")).unwrap();
        std::fs::create_dir_all(&se).unwrap();
        write_test_vpk(&se.join("hl2_misc_dir.vpk"), &[("models/props_c17/oildrum001.mdl", b"mdl"), ("models/props_junk/wood_crate001a.mdl", b"mdl"), ("materials/x.vmt", b"vmt")]);
        write_test_vpk(&gd.join("garrysmod_dir.vpk"), &[("models/maxofs2d/cube_tool.mdl", b"mdl")]);
        std::fs::write(gd.join("models/eigene/kiste.mdl"), b"m").unwrap();
        std::fs::create_dir_all(se.join("models/props/de_inferno")).unwrap();
        std::fs::write(se.join("models/props/de_inferno/tree_small.mdl"), b"m").unwrap();
        std::fs::write(
            gd.join("settings/spawnlist_default/000-construction props.txt"),
            "\"TableToKeyValues\"\n{\n \"parentid\" \"0\"\n \"contents\"\n {\n  \"1\" { \"model\" \"models/props_c17/oildrum001.mdl\" \"type\" \"model\" }\n  \"2\" { \"model\" \"models\\\\props_junk\\\\wood_crate001a.mdl\" \"type\" \"model\" }\n  \"3\" { \"model\" \"models/gibt/es_nicht.mdl\" \"type\" \"model\" }\n }\n \"name\" \"Construction Props\"\n}\n",
        )
        .unwrap();
        let fs = GameFs::for_gmod_opts(&gd, false);
        let g = fs.model_groups();
        let sl = fs.spawnlists();
        // mitgelieferte Inhalte aus sourceengine gelten als Spielinhalt und werden nicht in die BSP gepackt
        let (tree, own) = ("models/props/de_inferno/tree_small.mdl", "models/eigene/kiste.mdl");
        let all = fs.list_files("models/", &[".mdl"]);
        assert!(all.iter().any(|f| f == tree), "{all:?}");
        assert_eq!(fs.source_of(tree), Some(AssetSource::Game));
        assert_eq!(fs.loose_only(tree), None);
        assert!(matches!(fs.source_of(own), Some(AssetSource::Loose(_))));
        assert!(fs.loose_only(own).is_some());
        std::fs::remove_dir_all(&root).ok();
        let labels: Vec<&str> = g.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels[..2], ["Half-Life 2", "Garry's Mod"], "{labels:?}");
        assert_eq!(g[0].1, vec!["models/props_c17/oildrum001.mdl", "models/props_junk/wood_crate001a.mdl"]);
        assert!(g.iter().any(|(l, m)| l.contains("garrysmod") && m == &vec!["models/eigene/kiste.mdl".to_string()]), "{g:?}");
        // lose Modelle in GarrysMod/sourceengine (wie in Hammer)
        assert!(g.iter().any(|(l, m)| l.starts_with("Source Engine") && m == &vec!["models/props/de_inferno/tree_small.mdl".to_string()]), "{g:?}");
        assert_eq!(sl, vec![("Construction Props".to_string(), vec!["models/props_c17/oildrum001.mdl".to_string(), "models/props_junk/wood_crate001a.mdl".to_string()])]);
    }

    #[test]
    fn gameinfo_search_paths() {
        let root = std::env::temp_dir().join(format!("amboss_gi_{}", std::process::id()));
        let gd = root.join("garrysmod");
        std::fs::create_dir_all(&gd).unwrap();
        std::fs::write(
            gd.join("gameinfo.txt"),
            "\"GameInfo\"\n{\n FileSystem\n {\n  SearchPaths\n  {\n   game+mod garrysmod/garrysmod.vpk\n   game \"|all_source_engine_paths|sourceengine/hl2_textures.vpk\"\n   game |gameinfo_path|extra_dir.vpk // Kommentar\n   game |all_source_engine_paths|hl2\n  }\n }\n}\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("hl2")).unwrap();
        let v = gameinfo_vpks(&gd);
        let dirs = gameinfo_dirs(&gd);
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(dirs, vec![root.join("hl2")]);
        assert_eq!(v, vec![root.join("garrysmod/garrysmod_dir.vpk"), root.join("sourceengine/hl2_textures_dir.vpk"), gd.join("extra_dir.vpk")]);
    }

    /// Schreibt eine minimale VPK v2 (alle Daten in der _dir-Datei)
    pub fn write_test_vpk(path: &Path, files: &[(&str, &[u8])]) {
        let mut tree = Vec::new();
        let mut data = Vec::new();
        // nach Endung / Pfad gruppieren (hier: jede Datei einzeln)
        for (full, content) in files {
            let (dir, file) = full.rsplit_once('/').unwrap_or((" ", full));
            let (name, ext) = file.rsplit_once('.').unwrap();
            for s in [ext, dir, name] {
                tree.extend_from_slice(s.as_bytes());
                tree.push(0);
            }
            tree.extend_from_slice(&0u32.to_le_bytes()); // crc
            tree.extend_from_slice(&2u16.to_le_bytes()); // preload = 2 Bytes
            tree.extend_from_slice(&IN_DIR.to_le_bytes());
            tree.extend_from_slice(&(data.len() as u32).to_le_bytes());
            tree.extend_from_slice(&((content.len() - 2) as u32).to_le_bytes());
            tree.extend_from_slice(&0xffffu16.to_le_bytes());
            tree.extend_from_slice(&content[..2]);
            data.extend_from_slice(&content[2..]);
            tree.extend_from_slice(&[0, 0]); // Ende der Namen- und Pfadliste
        }
        tree.push(0);
        let mut out = Vec::new();
        out.extend_from_slice(&VPK_SIG.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(tree.len() as u32).to_le_bytes());
        out.extend_from_slice(&[0u8; 16]);
        out.extend_from_slice(&tree);
        out.extend_from_slice(&data);
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn vpk_roundtrip() {
        let dir = std::env::temp_dir().join(format!("amboss_vpk_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("test_dir.vpk");
        write_test_vpk(&p, &[("materials/dev/a.vmt", b"hello world"), ("materials/b.vtf", b"xyz123")]);
        let v = Vpk::open(&p).unwrap();
        assert_eq!(v.read("materials/dev/a.vmt").unwrap(), b"hello world");
        assert_eq!(v.read("materials/b.vtf").unwrap(), b"xyz123");
        let mut fs = GameFs::default();
        fs.vpks.push(v);
        assert_eq!(fs.list_materials(), vec!["dev/a".to_string()]);
        assert!(fs.read("MATERIALS\\DEV\\A.VMT").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gma_parse() {
        let mut b = Vec::new();
        b.extend_from_slice(b"GMAD");
        b.push(3);
        b.extend_from_slice(&[0u8; 16]);
        b.push(0); // keine required content
        for s in ["Mein Addon", "{}", "Autor"] {
            b.extend_from_slice(s.as_bytes());
            b.push(0);
        }
        b.extend_from_slice(&1i32.to_le_bytes());
        let content = b"VMT-INHALT";
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(b"materials/test/a.vmt\0");
        b.extend_from_slice(&(content.len() as u64).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(content);
        let dir = std::env::temp_dir().join(format!("amboss_gma_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.gma");
        std::fs::write(&p, &b).unwrap();
        let g = Gma::open(&p).unwrap();
        assert_eq!(g.read("materials/test/a.vmt").unwrap(), content);
        let mut fs = GameFs::default();
        fs.gmas.push(g);
        assert_eq!(fs.list_materials(), vec!["test/a".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
