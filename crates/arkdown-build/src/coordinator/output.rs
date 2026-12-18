use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::request::SigningPolicy;

/// Kind of deliverable published by a build stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BuildArtifactKind {
    Hap,
    Hsp,
    Har,
    App,
    Hqf,
    FastApp,
    Sidecar,
}

impl BuildArtifactKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hap => "hap",
            Self::Hsp => "hsp",
            Self::Har => "har",
            Self::App => "app",
            Self::Hqf => "hqf",
            Self::FastApp => "fast-app",
            Self::Sidecar => "sidecar",
        }
    }
}

/// Signing status of a published deliverable for the current build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArtifactSigningStatus {
    /// Package archive signed during (or verified signed by) this build.
    Signed,
    /// Package archive produced unsigned by this build.
    Unsigned,
    /// Sidecar file or unpackaged fast-app directory.
    NotApplicable,
}

impl ArtifactSigningStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Signed => "signed",
            Self::Unsigned => "unsigned",
            Self::NotApplicable => "not-applicable",
        }
    }
}

/// Typed per-artifact report entry published by its producing build stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildArtifactRecord {
    pub path: PathBuf,
    pub kind: BuildArtifactKind,
    pub signing: ArtifactSigningStatus,
    /// Whether this artifact is a primary package deliverable selected by the
    /// current build (e.g. signed HAP when signed, unsigned HAP when unsigned,
    /// or outer APP archive(s) for APP builds).
    pub primary: bool,
}

impl BuildArtifactRecord {
    pub fn new(
        path: PathBuf,
        kind: BuildArtifactKind,
        signing: ArtifactSigningStatus,
        primary: bool,
    ) -> Self {
        Self {
            path,
            kind,
            signing,
            primary,
        }
    }

    pub fn sidecar(path: PathBuf) -> Self {
        Self::new(
            path,
            BuildArtifactKind::Sidecar,
            ArtifactSigningStatus::NotApplicable,
            false,
        )
    }
}

/// Typed output of a complete build run.
#[derive(Debug, Default)]
pub struct BuildOutput {
    /// Primary packages consumed by parent APP assembly and device-test stages.
    pub artifact_paths: Vec<PathBuf>,
    /// Other deliverables published by the stages in this build, including unsigned packages.
    pub(crate) additional_artifacts: Vec<PathBuf>,
    /// Signing policy requested for this build invocation.
    pub signing_policy: SigningPolicy,
    /// Typed artifact records published by their producing stages.
    pub(crate) artifact_records: Vec<BuildArtifactRecord>,
}

impl BuildOutput {
    pub(crate) fn new(artifact_paths: Vec<PathBuf>) -> Self {
        Self {
            artifact_paths,
            additional_artifacts: Vec::new(),
            signing_policy: SigningPolicy::Auto,
            artifact_records: Vec::new(),
        }
    }

    pub(crate) fn with_additional_artifacts(mut self, paths: Vec<PathBuf>) -> Self {
        self.additional_artifacts = paths;
        self
    }

    pub(crate) fn with_signing_policy(mut self, policy: SigningPolicy) -> Self {
        self.signing_policy = policy;
        self
    }

    pub(crate) fn with_artifact_records(mut self, records: Vec<BuildArtifactRecord>) -> Self {
        self.artifact_records = records;
        self
    }

    pub(crate) fn extend(&mut self, output: Self) {
        self.artifact_paths.extend(output.artifact_paths);
        self.additional_artifacts
            .extend(output.additional_artifacts);
        self.signing_policy = output.signing_policy;
        self.artifact_records.extend(output.artifact_records);
    }

    /// Deterministic public result; only includes outputs registered by their producing stage.
    pub fn all_artifact_paths(&self) -> Vec<PathBuf> {
        let mut paths = self
            .artifact_paths
            .iter()
            .chain(&self.additional_artifacts)
            .chain(self.artifact_records.iter().map(|record| &record.path))
            .cloned()
            .collect::<Vec<_>>();
        paths.sort();
        paths.dedup();
        paths
    }

    /// Deterministic, deduplicated artifact records sorted by path.
    pub fn all_artifact_records(&self) -> Vec<BuildArtifactRecord> {
        let mut merged: BTreeMap<PathBuf, BuildArtifactRecord> = BTreeMap::new();
        for record in &self.artifact_records {
            merged
                .entry(record.path.clone())
                .and_modify(|existing| {
                    existing.primary |= record.primary;
                    if existing.kind == BuildArtifactKind::Sidecar
                        && record.kind != BuildArtifactKind::Sidecar
                    {
                        existing.kind = record.kind;
                    }
                    if existing.signing == ArtifactSigningStatus::NotApplicable
                        && record.signing != ArtifactSigningStatus::NotApplicable
                    {
                        existing.signing = record.signing;
                    }
                })
                .or_insert_with(|| record.clone());
        }
        for path in &self.artifact_paths {
            merged
                .entry(path.clone())
                .and_modify(|existing| existing.primary = true)
                .or_insert_with(|| {
                    BuildArtifactRecord::new(
                        path.clone(),
                        BuildArtifactKind::Sidecar,
                        ArtifactSigningStatus::NotApplicable,
                        true,
                    )
                });
        }
        for path in &self.additional_artifacts {
            merged
                .entry(path.clone())
                .or_insert_with(|| BuildArtifactRecord::sidecar(path.clone()));
        }
        merged.into_values().collect()
    }

    /// True when at least one deliverable produced by this build is signed.
    pub fn has_signed_artifacts(&self) -> bool {
        self.all_artifact_records()
            .iter()
            .any(|record| record.signing == ArtifactSigningStatus::Signed)
    }

    /// Demote primary flags when absorbing child module deliverables into an
    /// outer APP build while preserving each sub-package's signing status.
    pub(crate) fn demote_primary_records(&self) -> Vec<BuildArtifactRecord> {
        self.all_artifact_records()
            .into_iter()
            .map(|mut record| {
                record.primary = false;
                record
            })
            .collect()
    }
}
