//! A project selects one application implementation by id. Scene packages
//! retain their own version, streaming grid, camera, placements and audio.
use anyhow::{Context, Result, ensure};
use engine_render_api::{
    LocalShadows, RayAccelBackend, RenderOptions, SecondaryRays, ShadowMode, SurfaceMode,
};
use engine_sim::{
    SceneClock, ScenePackage, SceneRegistry,
    game::{ActionMap, GameInput, GameProject},
};
use serde::{Deserialize, Serialize, de};
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    fmt, fs,
    marker::PhantomData,
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    Hybrid,
    Screen,
    Vsm,
    Hardware,
}

impl Profile {
    pub fn options(self, ray_backend: RayAccelBackend) -> RenderOptions {
        let mut render = RenderOptions {
            ray_backend,
            ..Default::default()
        };
        match self {
            Self::Hybrid => {}
            Self::Vsm => render.shadow = ShadowMode::Vsm,
            Self::Screen => {
                render.shadow = ShadowMode::Vsm;
                render.rays = SecondaryRays::Screen;
                render.local_shadows = LocalShadows::Contact;
                render.reflections = SurfaceMode::Screen;
                render.transmission = SurfaceMode::Screen;
            }
            Self::Hardware => {
                render.rays = SecondaryRays::Hardware;
                render.shadow = ShadowMode::Mega;
                render.local_shadows = LocalShadows::Mega;
            }
        }
        render
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameManifest {
    pub version: u32,
    pub id: String,
    pub title: String,
    pub logic: String,
    pub entry: PathBuf,
    pub assets: Vec<PathBuf>,
    #[serde(deserialize_with = "unique_entries")]
    pub actions: ActionMap,
    pub runtime: RuntimeSettings,
    pub export: ExportSettings,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSettings {
    pub width: u32,
    pub height: u32,
    pub profile: Profile,
    pub look_scale: f32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportSettings {
    pub package: String,
    pub target: String,
    pub executable: String,
}

pub(crate) struct Project {
    pub manifest: GameManifest,
    pub scene: ScenePackage<SceneClock>,
    pub assets: PathBuf,
    pub input: GameInput,
}

impl Project {
    pub fn open<P: GameProject>(file: &Path, assets: Option<PathBuf>) -> Result<Self> {
        let base = file.parent().context("expected a game manifest")?;
        let base = if base.as_os_str().is_empty() {
            Path::new(".")
        } else {
            base
        };
        let manifest: GameManifest = read_json(file)?;
        let input = manifest.validate::<P>()?;
        let mut registry = SceneRegistry::default();
        P::register(&mut registry)?;
        let scene = registry.open(contained(base, &manifest.entry)?)?;
        for file in scene.package_files() {
            contained(scene.directory(), file)?;
        }
        for path in scene
            .asset_roots()
            .iter()
            .map(PathBuf::as_path)
            .chain(scene.declared_assets().iter().map(|a| a.path.as_path()))
        {
            relative(path)?;
        }
        let assets = assets.unwrap_or_else(|| base.join("assets"));
        for path in &manifest.assets {
            contained(&assets, path)?;
        }
        Ok(Self {
            manifest,
            scene,
            assets,
            input,
        })
    }
}

impl GameManifest {
    fn validate<P: GameProject>(&self) -> Result<GameInput> {
        ensure!(
            self.version == 1,
            "unsupported game manifest version {}",
            self.version
        );
        ensure!(
            self.logic == P::LOGIC && !self.logic.is_empty(),
            "this binary requires game logic {}",
            P::LOGIC
        );
        ensure!(
            (1..=64).contains(&self.id.len())
                && self
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "invalid game id"
        );
        relative(Path::new(&self.id))?;
        ensure!(
            !self.title.trim().is_empty() && !self.title.chars().any(char::is_control),
            "invalid window title"
        );
        ensure!(
            self.export.target == "windows-x86_64",
            "unsupported export target"
        );
        ensure!(
            self.export
                .package
                .strip_prefix("player-")
                .is_some_and(|name| !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')),
            "invalid player package"
        );
        let exe = Path::new(&self.export.executable);
        relative(exe)?;
        ensure!(
            exe.components().count() == 1
                && exe
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("exe")),
            "expected an .exe file name"
        );
        let normalized = relative(&self.entry)?;
        ensure!(
            !matches!(
                normalized
                    .split('/')
                    .next()
                    .unwrap()
                    .to_ascii_lowercase()
                    .as_str(),
                "game.json"
                    | "assets"
                    | crate::package::DAG_DIR
                    | engine_assets::ArchiveDirs::VTEX_DIR
            ),
            "entry collides with reserved data directory"
        );
        ensure!(
            self.entry
                .file_name()
                .is_some_and(|s| s == engine_sim::scene::SCENE_MANIFEST)
                && self.entry.components().count() >= 2,
            "entry must name a scene.json in its own directory"
        );
        let mut paths = BTreeSet::new();
        for path in &self.assets {
            let key = relative(path)?;
            ensure!(paths.insert(key.to_lowercase()), "duplicate resource {key}");
        }
        let runtime = &self.runtime;
        ensure!(
            (640..=7680).contains(&runtime.width) && (360..=4320).contains(&runtime.height),
            "unsupported viewport extent"
        );
        GameInput::new::<P>(&self.actions, runtime.look_scale)
    }
}

pub(crate) fn read_json<T: serde::de::DeserializeOwned>(file: &Path) -> Result<T> {
    let text = fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .with_context(|| format!("parse {}", file.display()))
}

/// Named actions and indexed files must have one unambiguous definition.
/// Normal BTreeMap deserialization silently replaces the earlier value.
pub(crate) fn unique_entries<'de, D, V>(input: D) -> Result<BTreeMap<String, V>, D::Error>
where
    D: de::Deserializer<'de>,
    V: Deserialize<'de>,
{
    struct Unique<V>(PhantomData<V>);

    impl<'de, V: Deserialize<'de>> de::Visitor<'de> for Unique<V> {
        type Value = BTreeMap<String, V>;

        fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            out.write_str("an object with unique keys")
        }

        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut result = BTreeMap::new();
            while let Some(name) = map.next_key::<String>()? {
                match result.entry(name) {
                    Entry::Vacant(entry) => {
                        entry.insert(map.next_value()?);
                    }
                    Entry::Occupied(entry) => {
                        return Err(de::Error::custom(format_args!(
                            "duplicate key {:?}",
                            entry.key()
                        )));
                    }
                }
            }
            Ok(result)
        }
    }

    input.deserialize_map(Unique(PhantomData))
}

/// Normalize separators for the file index. Reject alternate data streams,
/// device names and case-independent Windows path aliases before writing.
pub(crate) fn relative(path: &Path) -> Result<String> {
    let path_text = path.to_str().context("non UTF-8 package path")?;
    ensure!(
        path.components().all(|c| matches!(c, Component::Normal(_))),
        "expected relative game path {path_text:?}"
    );
    let invalid = |part: &str| {
        let upper = part.split('.').next().unwrap().to_ascii_uppercase();
        part.is_empty()
            || part.ends_with([' ', '.'])
            || part.contains([':', '*', '?', '"', '<', '>', '|'])
            || part.chars().any(char::is_control)
            || matches!(
                upper.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || ["COM", "LPT"].iter().any(|p| {
                upper.strip_prefix(p).is_some_and(|s| {
                    matches!(
                        s,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
            })
    };
    ensure!(
        !path_text.split(['/', '\\']).any(invalid),
        "invalid game path {path_text:?}"
    );
    Ok(path_text.replace('\\', "/"))
}

pub(crate) fn contained(base: &Path, file: &Path) -> Result<PathBuf> {
    relative(file)?;
    let path = base.join(file);
    let resolved = path
        .canonicalize()
        .with_context(|| format!("resolve {}", path.display()))?;
    ensure!(
        resolved.is_file() && resolved.starts_with(base.canonicalize()?),
        "resource outside root {}",
        path.display()
    );
    Ok(resolved)
}
