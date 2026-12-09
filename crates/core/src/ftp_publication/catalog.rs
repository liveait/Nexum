//! Metadata-only protection and executable startup selection have separate
//! representations. A journal without a live origin can only protect names.
use super::*;
use nexum_engine::ftp::{FtpNamespaceIdentity, FtpPublicationProtection};
use nexum_storage::{
    ftp_publication::{
        FtpPublicationObservation as Observation, FtpPublicationPhase as Phase,
        FtpPublicationWitness as Witness,
    },
    origin::OriginRecord,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
struct Entry {
    protection: Arc<FtpPublicationProtection>,
    parent: PathBuf,
    named: bool,
    excluding_operation: Option<String>,
    quarantined: bool,
}

#[derive(Clone, Default)]
pub struct FtpProtectionCatalog {
    entries: Vec<Entry>,
    errors: Vec<String>,
    instance_error: Option<String>,
}

struct StagingEntry {
    parent: PathBuf,
    parent_identity: FtpNamespaceIdentity,
    staging_leaf: String,
    file_identity: Option<FtpNamespaceIdentity>,
}

#[derive(Default)]
pub struct FtpStagingProtectionCatalog {
    entries: Vec<StagingEntry>,
    errors: Vec<String>,
    instance_error: Option<String>,
}

impl FtpStagingProtectionCatalog {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.instance_error.is_none()
    }

    pub fn protects_file(&self, file: &FtpNamespaceIdentity) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.file_identity.as_ref() == Some(file))
    }

    pub fn protects_leaf(&self, parent: &FtpNamespaceIdentity, leaf: &str) -> bool {
        self.entries
            .iter()
            .any(|entry| &entry.parent_identity == parent && entry.staging_leaf == leaf)
    }

    pub fn protections(
        &self,
    ) -> impl Iterator<
        Item = (
            &Path,
            &FtpNamespaceIdentity,
            &str,
            Option<&FtpNamespaceIdentity>,
        ),
    > {
        self.entries.iter().map(|entry| {
            (
                entry.parent.as_path(),
                &entry.parent_identity,
                entry.staging_leaf.as_str(),
                entry.file_identity.as_ref(),
            )
        })
    }

    pub fn instance_error(&self) -> Option<&str> {
        self.instance_error.as_deref()
    }

    pub fn diagnostics(&self) -> impl Iterator<Item = &str> {
        self.errors.iter().map(String::as_str)
    }

    fn diagnostic(&mut self, message: String) {
        self.instance_error.get_or_insert_with(|| message.clone());
        self.errors.push(message);
    }

    fn install_reserved(&mut self, attempt: &FtpResumeAttempt) -> Result<(), CoreError> {
        let protection = attempt.reserved_staging_protection()?;
        self.entries.push(StagingEntry {
            parent: Path::new(&attempt.binding().destination)
                .parent()
                .ok_or_else(invalid)?
                .to_owned(),
            parent_identity: protection.parent_identity().clone(),
            staging_leaf: protection.staging_leaf().to_owned(),
            file_identity: None,
        });
        Ok(())
    }

    fn install_held(&mut self, attempt: &FtpResumeAttempt) -> Result<(), CoreError> {
        let protection = attempt.held_staging_protection()?;
        self.entries.push(StagingEntry {
            parent: Path::new(&attempt.binding().destination)
                .parent()
                .ok_or_else(invalid)?
                .to_owned(),
            parent_identity: protection.parent_identity().clone(),
            staging_leaf: protection.staging_leaf().to_owned(),
            file_identity: Some(protection.file_identity().clone()),
        });
        Ok(())
    }
}
impl FtpProtectionCatalog {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.instance_error.is_none()
    }
    pub fn protects_file(&self, file: &FtpNamespaceIdentity) -> bool {
        self.entries
            .iter()
            .any(|e| e.protection.file_identity() == file)
    }
    pub fn blocks_prepared_parent(&self, parent: &FtpNamespaceIdentity) -> bool {
        self.entries
            .iter()
            .any(|e| e.excluding_operation.is_some() && e.protection.parent_identity() == parent)
    }
    pub fn named_entries_in<'a>(
        &'a self,
        parent: &'a FtpNamespaceIdentity,
    ) -> impl Iterator<Item = &'a FtpPublicationProtection> + 'a {
        self.named_protections()
            .filter_map(move |(_, p)| (p.parent_identity() == parent).then_some(p))
    }
    /// Original physical-parent lookup context for probes of replacement aliases.
    pub fn named_protections(&self) -> impl Iterator<Item = (&Path, &FtpPublicationProtection)> {
        self.entries
            .iter()
            .filter(|e| e.named)
            .map(|e| (e.parent.as_path(), e.protection.as_ref()))
    }
    /// Verify these recorded parent paths against their physical identities
    /// before relying on a localized entry, including a proof-only quarantine.
    pub fn bound_parents(&self) -> impl Iterator<Item = (&Path, &FtpNamespaceIdentity)> {
        self.entries
            .iter()
            .filter(|entry| entry.named || entry.quarantined)
            .map(|e| (e.parent.as_path(), e.protection.parent_identity()))
    }
    pub fn end_prepared_parent_exclusion(&mut self, operation_id: &str) {
        for entry in &mut self.entries {
            if entry.excluding_operation.as_deref() == Some(operation_id) {
                entry.excluding_operation = None;
            }
        }
    }
    pub fn quarantines_parent(&self, parent: &FtpNamespaceIdentity) -> bool {
        self.entries
            .iter()
            .any(|e| e.quarantined && e.protection.parent_identity() == parent)
    }
    pub fn instance_error(&self) -> Option<&str> {
        self.instance_error.as_deref()
    }
    pub fn diagnostics(&self) -> impl Iterator<Item = &str> {
        self.errors.iter().map(String::as_str)
    }

    fn install_plan(
        &mut self,
        plan: &FtpPublicationPlan,
        prepared: bool,
    ) -> Result<Arc<FtpPublicationProtection>, CoreError> {
        self.install_named(plan.binding(), plan.protection(), prepared)
    }

    fn install_named(
        &mut self,
        binding: &FtpResumeBinding,
        protection: FtpPublicationProtection,
        pending: bool,
    ) -> Result<Arc<FtpPublicationProtection>, CoreError> {
        let parent = Path::new(&binding.destination)
            .parent()
            .ok_or_else(invalid)?;
        let protection = Arc::new(protection);
        self.entries.push(Entry {
            protection: protection.clone(),
            parent: parent.to_owned(),
            named: true,
            excluding_operation: pending.then(|| binding.operation_id.clone()),
            quarantined: false,
        });
        Ok(protection)
    }
    fn install_proof(
        &mut self,
        (parent, protection): (PathBuf, FtpPublicationProtection),
        quarantined: bool,
    ) {
        self.entries.push(Entry {
            protection: Arc::new(protection),
            parent,
            named: false,
            excluding_operation: None,
            quarantined,
        });
    }
}

#[derive(Clone)]
pub(super) enum RecoverySource {
    Prepared(FtpPublicationPlan),
    Staged(ftp::FtpStagedCompletion),
}

pub struct FtpRecoveryCandidate {
    pub(super) task: StoredTask,
    pub(super) attempt: FtpResumeAttempt,
    pub(super) source: RecoverySource,
    protection: Arc<FtpPublicationProtection>,
}

pub struct FtpPrefixRecoveryCandidate {
    pub(super) task: StoredTask,
    pub(super) attempt: FtpResumeAttempt,
}

impl FtpPrefixRecoveryCandidate {
    pub fn task_id(&self) -> &TaskId {
        &self.task.id
    }

    pub fn attempt(&self) -> &FtpResumeAttempt {
        &self.attempt
    }
}
impl FtpRecoveryCandidate {
    pub fn task_id(&self) -> &TaskId {
        &self.task.id
    }
    pub fn operation_id(&self) -> &str {
        &self.attempt.stored.origin.operation_id
    }
    pub fn protection(&self) -> &FtpPublicationProtection {
        &self.protection
    }
}

pub struct ServerPublicationRecovery {
    pub restored: usize,
    pub candidates: Vec<FtpRecoveryCandidate>,
    pub protections: FtpProtectionCatalog,
    pub prefix_candidates: Vec<FtpPrefixRecoveryCandidate>,
    pub staging_protections: FtpStagingProtectionCatalog,
}

#[derive(Default)]
struct Selection {
    catalog: FtpProtectionCatalog,
    prepared: Vec<FtpRecoveryCandidate>,
    failures: Vec<(StoredTask, OriginRecord, String)>,
    prefix: Vec<FtpPrefixRecoveryCandidate>,
    staging: FtpStagingProtectionCatalog,
}

fn independent_protection(
    observation: &Observation,
    instance: &str,
) -> Option<(PathBuf, FtpPublicationProtection)> {
    let Witness::Active { origin, .. } = observation.witness() else {
        return None;
    };
    let record = observation.independent_completion()?;
    let proof = FtpCompletionProof::decode(&record.proof).ok()?;
    if proof.progress().downloaded_bytes != record.trusted_bytes
        || proof.progress().total_bytes != Some(record.trusted_bytes)
    {
        return None;
    }
    let binding = crate::ftp_resume::binding(origin, instance).ok()?;
    let absolute = binding.destination.strip_prefix('/')?;
    if absolute
        .split('/')
        .any(|part| matches!(part, "" | "." | ".."))
    {
        return None;
    }
    let parent = Path::new(&binding.destination).parent()?.to_owned();
    let protection = proof
        .protection_for(&FtpCompletionRequest {
            binding: &binding,
            attempt_generation: &record.producing_generation,
        })
        .ok()?;
    Some((parent, protection))
}

fn inconsistent(diagnostic: &str) -> CoreError {
    EngineError::Failed(diagnostic.into()).into()
}

impl Selection {
    fn observe(&mut self, observation: &Observation, instance: &str) {
        if let Err(error) = self.classify(observation, instance) {
            let message = match error {
                CoreError::Engine(engine) => engine.to_string(),
                other => format!("{other:?}"),
            };
            if let Some(protection) = independent_protection(observation, instance) {
                self.catalog.install_proof(protection, true);
            } else {
                self.catalog
                    .instance_error
                    .get_or_insert_with(|| message.clone());
            }
            self.catalog.errors.push(message.clone());
            if let Witness::Active { task, origin } = observation.witness()
                && task.state != TaskState::Completed
            {
                self.failures.push((task.clone(), origin.clone(), message));
            }
        }
    }

    fn classify(&mut self, obs: &Observation, instance: &str) -> Result<(), CoreError> {
        let header = obs.journal_header().map_err(inconsistent)?;
        let plan = obs
            .plan_bytes()
            .map_err(inconsistent)?
            .map(FtpPublicationPlan::decode)
            .transpose()
            .map_err(engine_error)?;
        if let (Some(header), Some(plan)) = (header, &plan) {
            let binding = plan.binding();
            if header.instance_id() != instance
                || header.instance_id() != binding.server_instance_id
                || header.operation_id() != binding.operation_id
                || header.task_id() != binding.task_id
                || header.owner_generation() != plan.owner_generation()
                || header.authorization() != plan.authorization()
            {
                return Err(inconsistent(
                    "FTP journal header disagrees with publication plan",
                ));
            }
        }
        match obs.witness() {
            Witness::Unbound { .. } => Err(inconsistent(
                "FTP publication has no matching active origin",
            )),
            Witness::Orphan {
                instance_id,
                operation_id,
            } => {
                let plan = plan.ok_or_else(invalid)?;
                if plan.binding().server_instance_id != instance_id
                    || plan.binding().operation_id != operation_id
                {
                    return Err(invalid());
                }
                self.catalog.install_plan(&plan, false)?;
                Ok(())
            }
            Witness::Active { task, origin } => {
                let valid_active_binding = crate::ftp_resume::binding(origin, instance).is_ok()
                    && task.source.as_str() == origin.canonical_url
                    && task.destination.as_str() == origin.destination;
                let stored_attempt = match obs.active_attempt() {
                    Ok(attempt) => attempt.cloned(),
                    Err(message) if plan.is_none() && valid_active_binding => {
                        self.staging.diagnostic(message.to_owned());
                        return Err(inconsistent(message));
                    }
                    Err(message) => return Err(inconsistent(message)),
                };
                let attempt = match stored_attempt.map(typed).transpose() {
                    Ok(attempt) => attempt,
                    Err(error)
                        if plan.is_none()
                            && valid_active_binding
                            && obs.active_attempt().ok().flatten().is_some_and(|attempt| {
                                attempt.checkpoint.is_some() && attempt.completion.is_none()
                            }) =>
                    {
                        let message = format!("{error:?}");
                        self.staging.diagnostic(message.clone());
                        self.failures.push((task.clone(), origin.clone(), message));
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                };
                if let Some(plan) = plan {
                    let attempt = attempt.ok_or_else(invalid)?;
                    let intent = attempt.stored.publication.as_ref().ok_or_else(invalid)?;
                    let completion = Completion::from_attempt(&attempt)?;
                    plan.check_request(
                        &completion.request(&intent.owner_generation, &intent.authorization),
                    )
                    .map_err(engine_error)?;
                    let prepared = obs.phase().map_err(inconsistent)? == Some(Phase::Prepared);
                    if !prepared && intent.owner_generation != attempt.generation() {
                        return Err(invalid());
                    }
                    let protection = self.catalog.install_plan(&plan, prepared)?;
                    if prepared && !matches!(task.state, TaskState::Created | TaskState::Completed)
                    {
                        self.prepared.push(FtpRecoveryCandidate {
                            task: task.clone(),
                            attempt,
                            source: RecoverySource::Prepared(plan),
                            protection,
                        });
                    }
                } else if attempt.as_ref().is_some_and(|a| a.completion().is_some()) {
                    let attempt = attempt.ok_or_else(invalid)?;
                    if let Some(crate::ftp_resume::FtpStagingView::Held { reservation, .. }) =
                        attempt.staging()
                    {
                        if !valid_active_binding {
                            return Err(invalid());
                        }
                        let staged = ftp::FtpStagedCompletion::from_proofs(
                            &FtpCompletionRequest {
                                binding: attempt.binding(),
                                attempt_generation: attempt
                                    .completion_generation()
                                    .ok_or_else(invalid)?,
                            },
                            attempt.completion().ok_or_else(invalid)?,
                            reservation,
                            attempt.proof().ok_or_else(invalid)?,
                        )
                        .map_err(engine_error)?;
                        let pending = matches!(
                            task.state,
                            TaskState::Downloading | TaskState::Queued | TaskState::Retrying
                        );
                        let protection = self.catalog.install_named(
                            attempt.binding(),
                            staged.protection(),
                            pending,
                        )?;
                        if pending {
                            self.prepared.push(FtpRecoveryCandidate {
                                task: task.clone(),
                                attempt,
                                source: RecoverySource::Staged(staged),
                                protection,
                            });
                        }
                    } else {
                        self.catalog.install_proof(
                            independent_protection(obs, instance).ok_or_else(invalid)?,
                            false,
                        );
                        if !matches!(task.state, TaskState::Created | TaskState::Completed) {
                            let message = "FTP completion has no trusted staging locator for offline publication";
                            self.catalog.errors.push(message.into());
                            self.failures
                                .push((task.clone(), origin.clone(), message.into()));
                        }
                    }
                } else if let Some(attempt) = attempt {
                    if attempt.proof().is_none() {
                        if matches!(
                            attempt.staging(),
                            Some(crate::ftp_resume::FtpStagingView::Reserved(_))
                        ) {
                            self.staging.install_reserved(&attempt)?;
                        } else if attempt.completion().is_none() {
                            let message =
                                "unfinished FTP attempt is missing required locator evidence";
                            self.staging.diagnostic(message.into());
                            self.failures
                                .push((task.clone(), origin.clone(), message.into()));
                        }
                    } else {
                        match attempt.staging() {
                            Some(crate::ftp_resume::FtpStagingView::Held { .. }) => {
                                self.prefix.push(FtpPrefixRecoveryCandidate {
                                    task: task.clone(),
                                    attempt,
                                });
                            }
                            Some(crate::ftp_resume::FtpStagingView::Reserved(_)) => {
                                return Err(invalid());
                            }
                            None => {
                                let message =
                                    "FTP prefix checkpoint is missing required locator evidence";
                                self.staging.diagnostic(message.into());
                                self.failures
                                    .push((task.clone(), origin.clone(), message.into()));
                            }
                        }
                    }
                }
                Ok(())
            }
        }
    }
}

impl Core<SqliteRepository> {
    fn select_publications(&self) -> Result<Selection, CoreError> {
        let instance = self.repository.instance_id()?;
        let mut selected = Selection::default();
        for obs in self.repository.observe_ftp_publications()? {
            selected.observe(&obs, &instance);
        }
        Ok(selected)
    }

    pub fn read_ftp_publication_catalog(&self) -> Result<FtpProtectionCatalog, CoreError> {
        Ok(self.select_publications()?.catalog)
    }
    /// Caller owns exclusive startup. File and namespace work begins only after Ready.
    pub fn recover_server_publications(
        &mut self,
        mut has_http_receipt: impl FnMut(&StoredTask) -> bool,
    ) -> Result<ServerPublicationRecovery, CoreError> {
        let mut selected = self.select_publications()?;
        let mut rearmed = Vec::with_capacity(selected.prefix.len());
        for mut candidate in selected.prefix.drain(..) {
            match self.rearm_ftp_attempt(&candidate.task.id, &candidate.attempt) {
                Ok(attempt) => {
                    candidate.attempt = attempt;
                    if let Err(error) = selected.staging.install_held(&candidate.attempt) {
                        let message = format!("{error:?}");
                        selected.staging.diagnostic(message.clone());
                        selected.failures.push((
                            candidate.task.clone(),
                            candidate.attempt.stored.origin.clone(),
                            message,
                        ));
                        continue;
                    }
                    rearmed.push(candidate);
                }
                Err(error) => {
                    let message = format!("{error:?}");
                    selected.staging.diagnostic(message.clone());
                    selected.failures.push((
                        candidate.task.clone(),
                        candidate.attempt.stored.origin.clone(),
                        message,
                    ));
                }
            }
        }
        selected.prefix = rearmed;
        for (task, origin, diagnostic) in &selected.failures {
            self.repository
                .fail_unclaimed_ftp_publication(task, origin, diagnostic)?;
        }
        let restored = self.recover_selecting(|repo, task| {
            if repo.has_ftp_provenance(&task.id)? {
                return Ok(selected.prepared.iter().any(|c| c.task == *task)
                    || selected.prefix.iter().any(|c| c.task == *task));
            }
            Ok(has_http_receipt(task))
        })?;
        for c in &mut selected.prepared {
            c.task.state = TaskState::Queued;
            c.task.progress.speed_bytes_per_second = 0;
            c.task.progress.eta_seconds = None;
            self.match_publication_task(&c.task)?;
        }
        for c in &mut selected.prefix {
            c.task.state = TaskState::Queued;
            c.task.progress.speed_bytes_per_second = 0;
            c.task.progress.eta_seconds = None;
            self.match_publication_task(&c.task)?;
        }
        Ok(ServerPublicationRecovery {
            restored,
            candidates: selected.prepared,
            protections: selected.catalog,
            prefix_candidates: selected.prefix,
            staging_protections: selected.staging,
        })
    }
}
