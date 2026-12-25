//! Applies discovery batches to the canvas without disturbing what is on it.

use crate::{
    discovery::{Batch, Generation, Progress, ScanEnd},
    identity::{AssetId, Catalog, Reconciled},
    layout,
    scene::{ObjectId, Scene},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ingestion {
    /// No directory has been opened.
    None,
    Running(Progress),
    Ended(Progress, ScanEnd),
}

/// The scene, the assets placed in it and the discovery that feeds them.
pub struct Workspace {
    scene: Scene<AssetId>,
    catalog: Catalog,
    generation: Option<Generation>,
    ingestion: Ingestion,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            scene: Scene::default(),
            catalog: Catalog::default(),
            generation: None,
            ingestion: Ingestion::None,
        }
    }
}

impl Workspace {
    /// Replaces the contents for a newly opened directory. Object and asset IDs
    /// from before stay invalid, and only batches from
    /// `generation` are accepted from here on.
    pub fn begin(&mut self, generation: Generation) {
        self.close();
        self.generation = Some(generation);
        self.ingestion = Ingestion::Running(Progress::default());
    }

    /// Empties the workspace. IDs stay invalid, and every batch is ignored.
    pub fn close(&mut self) {
        self.scene.clear();
        self.catalog.clear();
        self.generation = None;
        self.ingestion = Ingestion::None;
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
                self.scene
                    .insert(layout::slot(self.scene.objects().len()), id);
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

    pub fn scene(&self) -> &Scene<AssetId> {
        &self.scene
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn ingestion(&self) -> &Ingestion {
        &self.ingestion
    }

    /// For moving and resizing objects. Only discovery adds or removes them.
    pub fn scene_mut(&mut self) -> &mut Scene<AssetId> {
        &mut self.scene
    }

    /// The object that shows an asset. Assets are placed in the order that the
    /// catalog issues their IDs, so the scene is sorted by both.
    pub fn object_of(&self, asset: AssetId) -> Option<ObjectId> {
        let objects = self.scene.objects();
        let index = objects.binary_search_by_key(&asset, |object| object.payload);
        Some(objects[index.ok()?].id)
    }
}
