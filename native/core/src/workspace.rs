//! Applies discovery batches to the canvas without disturbing what is on it.

use std::borrow::Cow;

use crate::{
    discovery::{Batch, Generation, Progress, ScanEnd},
    identity::{AssetId, Catalog, Reconciled},
    spatial::{ObjectId, Point, Rect, Scene},
};

const SAMPLES: usize = 6;
const COLUMNS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tile {
    Sample(usize),
    Asset(AssetId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ingestion {
    /// No directory has been opened.
    None,
    Running(Progress),
    Ended(Progress, ScanEnd),
}

/// The scene, the assets placed in it and the discovery that feeds them.
pub struct Workspace {
    scene: Scene<Tile>,
    catalog: Catalog,
    generation: Option<Generation>,
    ingestion: Ingestion,
}

impl Default for Workspace {
    fn default() -> Self {
        let mut workspace = Self {
            scene: Scene::default(),
            catalog: Catalog::default(),
            generation: None,
            ingestion: Ingestion::None,
        };
        workspace.place_samples();
        workspace
    }
}

impl Workspace {
    /// Replaces the contents for a newly opened directory. Object, asset and
    /// resource IDs from before stay invalid, and only batches from
    /// `generation` are accepted from here on.
    pub fn begin(&mut self, generation: Generation) {
        self.scene.clear();
        self.catalog.clear();
        self.place_samples();
        self.generation = Some(generation);
        self.ingestion = Ingestion::Running(Progress::default());
    }

    /// Appends one object per newly observed locator and returns the new assets.
    /// Existing objects keep their IDs and positions. A batch from any other
    /// generation, or one arriving after the end, changes nothing and returns `None`.
    pub fn apply(&mut self, batch: Batch) -> Option<Vec<AssetId>> {
        if self.generation != Some(batch.generation)
            || !matches!(self.ingestion, Ingestion::Running(_))
        {
            return None;
        }
        let mut added = Vec::with_capacity(batch.observations.len());
        for observation in batch.observations {
            if let Reconciled::New { id, .. } = self.catalog.observe(observation) {
                self.place(Tile::Asset(id));
                added.push(id);
            }
        }
        self.ingestion = match (batch.end, &self.ingestion) {
            (None, _) => Ingestion::Running(batch.progress),
            // The reader vanished, so the totals received so far are the best known.
            (Some(ScanEnd::Interrupted), Ingestion::Running(progress)) => {
                Ingestion::Ended(progress.clone(), ScanEnd::Interrupted)
            }
            (Some(end), _) => Ingestion::Ended(batch.progress, end),
        };
        Some(added)
    }

    pub fn scene(&self) -> &Scene<Tile> {
        &self.scene
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn ingestion(&self) -> &Ingestion {
        &self.ingestion
    }

    pub fn move_object(&mut self, id: ObjectId, delta: Point) {
        self.scene.translate(id, delta);
    }

    pub fn label(&self, tile: Tile) -> Cow<'_, str> {
        match tile {
            Tile::Sample(index) => format!("Sample {index}").into(),
            Tile::Asset(id) => self
                .catalog
                .get(id)
                .map(|asset| asset.locator.display_name())
                .unwrap_or_default(),
        }
    }

    fn place_samples(&mut self) {
        for index in 1..=SAMPLES {
            self.place(Tile::Sample(index));
        }
    }

    fn place(&mut self, tile: Tile) {
        let index = self.scene.len();
        self.scene.insert(
            Rect {
                origin: Point {
                    x: 32.0 + (index % COLUMNS) as f32 * 172.0,
                    y: 32.0 + (index / COLUMNS) as f32 * 106.0,
                },
                width: 152.0,
                height: 88.0,
            },
            tile,
        );
    }
}
