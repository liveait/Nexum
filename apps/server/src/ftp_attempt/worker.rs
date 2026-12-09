use super::*;
use ftp::{FtpCheckpointRequest, FtpReceiveError, FtpResumeRequest, FtpTransferSessionRequest};
use nexum_core::nexum_storage::ftp_publication::FtpPublicationWorkerRepository;

fn local(error: impl std::fmt::Display) -> Failure {
    Failure::Failed(error.to_string())
}

impl Launch {
    pub(super) fn start(self, state: &Arc<Mutex<ServerState>>) {
        let owner = self.owner.clone();
        let shared = state.clone();
        // The supervisor is the sole holder of the receive owner's real JoinHandle.
        // The owner itself joins the Engine session and recovers its original handles.
        let fallback = owner.clone();
        let result = std::thread::Builder::new()
            .name("ftp-join".into())
            .spawn(move || {
                let state = shared.clone();
                let worker = std::thread::Builder::new()
                    .name("ftp-attempt".into())
                    .spawn(move || {
                        let outcome = self.run(&state);
                        #[cfg(test)]
                        ftp_recovery::hook(&state, "before-network-owner-exit");
                        outcome
                    });
                let outcome = worker
                    .ok()
                    .and_then(|handle| handle.join().ok())
                    .unwrap_or(Settlement::Unresolved);
                settle(&owner, &shared, outcome);
            });
        if result.is_err() {
            settle(&fallback, state, Settlement::Unresolved);
        }
    }

    fn current(&self, s: &ServerState) -> Result<(), Failure> {
        let id = TaskId::from(self.owner.origin.task_id.clone());
        if s.ftp.removing(&id) || self.owner.cancelled.load(Ordering::Acquire) {
            return Err(Failure::Removing);
        }
        let registered = s
            .ftp
            .network
            .entries
            .get(&id)
            .and_then(|e| e.owner.as_ref())
            .is_some_and(|o| Arc::ptr_eq(o, &self.owner));
        if !registered
            || typed_origin(s, &id).ok().flatten().as_ref() != Some(&self.owner.origin)
            || !s
                .core
                .load_ftp_attempt(&id)
                .ok()
                .flatten()
                .is_some_and(|a| a.matches_snapshot(&self.attempt))
        {
            return Err(Failure::Unresolved(
                "FTP durable owner changed; inspect the attempt before removal",
            ));
        }
        Ok(())
    }

    fn run(mut self, state: &Arc<Mutex<ServerState>>) -> Settlement {
        match self.receive(state) {
            Ok(settled) => settled,
            Err(Failure::Removing) => Settlement::Removing,
            Err(Failure::Unresolved(message)) => {
                eprintln!("{message}");
                Settlement::Unresolved
            }
            Err(Failure::Failed(diagnostic)) => {
                let mut s = state.lock_state();
                if self.current(&s).is_err()
                    || s.core.fail_ftp_staging(&self.attempt, &diagnostic).is_err()
                {
                    return Settlement::Unresolved;
                }
                refresh_http_bandwidth(&s);
                Settlement::Failed
            }
        }
    }

    fn receive(&mut self, state: &Arc<Mutex<ServerState>>) -> Result<Settlement, Failure> {
        self.current(&state.lock_state())?;
        let parent =
            ftp::open_download_parent(self.attempt.binding(), &self.data).map_err(local)?;
        let token = reservation(&self.attempt)
            .map_err(|_| Failure::Unresolved("missing FTP staging reservation"))?
            .clone();
        let leaf = token
            .reserved_protection(self.attempt.binding())
            .map_err(local)?
            .staging_leaf()
            .to_owned();
        let mut file = match self.attempt.staging() {
            Some(FtpStagingView::Reserved(_)) => {
                let mut file =
                    ftp::create_reserved_staging(&parent, self.attempt.binding(), &token)
                        .map_err(local)?;
                let proof = self.checkpoint(&mut file, &parent, Progress::default())?;
                let mut s = state.lock_state();
                self.current(&s)?;
                self.attempt = s
                    .core
                    .save_ftp_checkpoint(&self.attempt, &proof)
                    .map_err(|_| {
                        Failure::Unresolved(
                            "could not confirm the first FTP checkpoint; staging retained",
                        )
                    })?;
                s.namespace.update_staging(&self.attempt).map_err(|_| {
                    Failure::Unresolved("could not bind FTP file identity; staging retained")
                })?;
                let id = TaskId::from(self.attempt.binding().task_id.clone());
                self.attempt = s.core.rearm_ftp_attempt(&id, &self.attempt).map_err(|_| {
                    Failure::Unresolved(
                        "could not claim the first FTP checkpoint; staging retained",
                    )
                })?;
                s.ftp.network.entries.get_mut(&id).unwrap().expected = Some(self.attempt.clone());
                file
            }
            Some(FtpStagingView::Held { .. }) => {
                ftp::open_held_staging(&parent, &token, self.resume_request()?).map_err(local)?
            }
            None => return Err(Failure::Unresolved("FTP staging lost its locator")),
        };
        self.repair_progress(state, &mut file, &parent)?;
        let mut handles = (file, parent);
        let mut alternate = None;
        loop {
            let (file, parent) = handles;
            let coordinator = {
                let s = state.lock_state();
                self.current(&s)?;
                s.origins.clone()
            };
            let credentials = coordinator
                .transfer_credentials(&self.owner.origin)
                .map_err(|e| Failure::Failed(e.message))?;
            let address = self
                .attempt
                .binding()
                .source_origin
                .strip_prefix("ftp://")
                .ok_or_else(|| Failure::Failed("invalid FTP origin".into()))?;
            self.current(&state.lock_state())?;
            let endpoint = match alternate.take() {
                Some(address) => Ok(address),
                None => address.to_socket_addrs().and_then(|mut addresses| {
                    let first = addresses
                        .next()
                        .ok_or_else(|| io::Error::other("empty FTP address"))?;
                    alternate = addresses.find(|address| *address != first);
                    Ok(first)
                }),
            };
            let endpoint = match endpoint {
                Ok(endpoint) => endpoint,
                Err(_) if self.retry(state)? => {
                    handles = (file, parent);
                    continue;
                }
                Err(_) => {
                    return Err(Failure::Failed(
                        "FTP origin address resolution failed".into(),
                    ));
                }
            };
            self.current(&state.lock_state())?;
            let control = self.owner.next_control()?;
            let request = FtpTransferSessionRequest {
                endpoint,
                credentials,
                command_path: self.attempt.binding().command_path.clone(),
                staging: file,
                parent,
                binding: self.attempt.binding().clone(),
                owner_generation: self.attempt.generation().to_owned(),
                prefix_proof: Some(self.resume_request()?.proof.clone()),
                control,
            };
            let session = self.factory.start(request).map_err(local)?;
            let mut reporter = ProgressReporter::default();
            let mut acknowledged = false;
            let mut failure = None;
            loop {
                if self.owner.cancelled.load(Ordering::Acquire) {
                    session.cancel();
                    break;
                }
                if matches!(
                    session.state(),
                    EngineTaskState::Completed | EngineTaskState::Failed
                ) {
                    break;
                }
                // The channel wakes the current session. The owner keeps pause requested
                // if this session finishes before its acknowledgement and needs a retry.
                if self.owner.pause_requested.load(Ordering::Acquire)
                    || self
                        .requests
                        .recv_timeout(Duration::from_millis(20))
                        .is_ok()
                {
                    #[cfg(test)]
                    ftp_recovery::hook(state, "before-network-session-pause");
                    match session.pause() {
                        Ok(true) => {
                            acknowledged = true;
                            session.cancel();
                        }
                        Ok(false) => {}
                        Err(error) => {
                            session.cancel();
                            failure = Some(local(error));
                        }
                    }
                    break;
                }
                let progress = session.progress();
                if reporter.should_persist(&progress) {
                    let result = self.record_progress(state, &progress);
                    if let Err(error) = result {
                        session.cancel();
                        failure = Some(error);
                        break;
                    }
                    reporter.record(&progress);
                }
            }
            let outcome = session.wait();
            if let Some(error) = failure {
                return Err(error);
            }
            let mut file = outcome.staging;
            let parent = outcome.parent;
            self.current(&state.lock_state())?;
            match outcome.result {
                Ok(proof) => return self.publish(state, &file, &parent, &leaf, &proof),
                Err(FtpReceiveError::Cancelled) if acknowledged => {
                    return self.pause(state, &mut file, &parent, outcome.progress);
                }
                Err(
                    FtpReceiveError::NetworkIo(..)
                    | FtpReceiveError::TimedOut(_)
                    | FtpReceiveError::Rejected(_, 421 | 425 | 426),
                ) if self.retry(state)? => {
                    self.repair_progress(state, &mut file, &parent)?;
                    handles = (file, parent);
                }
                Err(error) => return Err(local(error)),
            }
        }
    }

    fn retry(&self, state: &Arc<Mutex<ServerState>>) -> Result<bool, Failure> {
        let mut s = state.lock_state();
        self.current(&s)?;
        s.core.retry_ftp_staging(&self.attempt).map_err(|_| {
            Failure::Unresolved("could not confirm FTP retry ownership; staging retained")
        })
    }

    fn repair_progress(
        &self,
        state: &Arc<Mutex<ServerState>>,
        file: &mut File,
        parent: &File,
    ) -> Result<(), Failure> {
        // Only the proof-bound original handles can authorize discarding an uncommitted tail.
        let progress = ftp::repair_uncommitted_tail(
            file,
            parent,
            self.resume_request()?,
            &self.owner.next_control()?,
        )
        .map_err(|error| match error {
            FtpReceiveError::LocalIo(_) => Failure::Unresolved(
                "could not confirm the synced FTP tail repair; staging retained",
            ),
            other => local(other),
        })?;
        self.record_progress(state, &progress)
    }

    fn record_progress(
        &self,
        state: &Arc<Mutex<ServerState>>,
        progress: &Progress,
    ) -> Result<(), Failure> {
        let mut s = state.lock_state();
        self.current(&s)?;
        s.core
            .update_ftp_staging_progress(&self.attempt, progress)
            .map_err(|_| {
                Failure::Unresolved("could not persist live FTP progress; staging retained")
            })
    }

    fn resume_request(&self) -> Result<FtpResumeRequest<'_>, Failure> {
        Ok(FtpResumeRequest {
            binding: self.attempt.binding(),
            attempt_generation: self.attempt.generation(),
            proof: self
                .attempt
                .proof()
                .ok_or(Failure::Unresolved("FTP attempt lost its committed prefix"))?,
        })
    }
    fn checkpoint(
        &self,
        file: &mut File,
        parent: &File,
        progress: Progress,
    ) -> Result<ftp::FtpPrefixProof, Failure> {
        let request = FtpCheckpointRequest {
            binding: self.attempt.binding(),
            attempt_generation: self.attempt.generation(),
            trusted_bytes: progress.downloaded_bytes,
            total_bytes: progress.total_bytes,
        };
        ftp::checkpoint(request, file, parent, &self.owner.next_control()?).map_err(|_| {
            Failure::Unresolved("could not sync the exact FTP checkpoint; staging retained")
        })
    }
    fn pause(
        &mut self,
        state: &Arc<Mutex<ServerState>>,
        file: &mut File,
        parent: &File,
        progress: Progress,
    ) -> Result<Settlement, Failure> {
        let checkpoint = self
            .attempt
            .checkpoint_joined_tail(file, parent, progress, &self.owner.next_control()?)
            .map_err(|_| {
                Failure::Unresolved("could not verify the joined FTP prefix; staging retained")
            })?;
        let disposition = {
            let mut s = state.lock_state();
            self.current(&s)?;
            s.core.pause_ftp_checkpoint(&checkpoint).map_err(|_| {
                Failure::Unresolved(
                    "FTP pause checkpoint disposition is unresolved; staging retained",
                )
            })?
        };
        match disposition {
            FtpPauseCommit::Paused(paused) => self.attempt = *paused,
            FtpPauseCommit::RepairPrevious(repair) => {
                let receipt = repair
                    .repair_joined_tail(file, parent, &self.owner.next_control()?)
                    .map_err(|_| {
                        Failure::Unresolved("FTP checkpoint tail repair failed; staging retained")
                    })?;
                let mut s = state.lock_state();
                self.current(&s)?;
                s.core
                    .pause_ftp_at_repaired_checkpoint(&receipt)
                    .map_err(|_| {
                        Failure::Unresolved(
                            "could not save the repaired FTP pause; staging retained",
                        )
                    })?;
            }
        }
        let mut s = state.lock_state();
        s.ftp
            .network
            .entries
            .get_mut(&TaskId::from(self.owner.origin.task_id.clone()))
            .expect("registered until real join")
            .expected = Some(self.attempt.clone());
        refresh_http_bandwidth(&s);
        Ok(Settlement::Paused)
    }
    fn publish(
        &mut self,
        state: &Arc<Mutex<ServerState>>,
        file: &File,
        parent: &File,
        leaf: &str,
        proof: &ftp::FtpCompletionProof,
    ) -> Result<Settlement, Failure> {
        {
            let mut s = state.lock_state();
            self.current(&s)?;
            self.attempt = s
                .core
                .save_ftp_completion(&self.attempt, proof)
                .map_err(|_| {
                    Failure::Unresolved(
                        "FTP completion proof could not be confirmed; staging retained",
                    )
                })?;
        }
        let planned = self
            .attempt
            .plan_ftp_publication(file, parent, leaf)
            .map_err(|_| {
                Failure::Failed("FTP completion no longer matches its staging entry".into())
            })?;
        let db = FtpPublicationWorkerRepository::open_existing(
            &self.data.join(DATABASE_FILE),
            &self.attempt.binding().server_instance_id,
        )
        .map_err(|_| {
            Failure::Unresolved("FTP publication storage unavailable; staging retained")
        })?;
        let prepared = {
            let mut s = state.lock_state();
            self.current(&s)?;
            let prepared = s
                .core
                .persist_ftp_publication_plan(&self.attempt, planned)
                .map_err(|_| {
                    Failure::Unresolved(
                        "could not confirm FTP publication intent; staging retained",
                    )
                })?;
            s.namespace.protect_prepared(&prepared).map_err(|_| {
                Failure::Unresolved("could not bind names to the FTP publication intent")
            })?;
            prepared
        };
        #[cfg(test)]
        ftp_recovery::hook(state, "after-network-publication-intent");
        let published = match prepared.publish_on_worker(&db, parent, &self.owner.next_control()?) {
            Ok(proof) => proof,
            Err(_) => {
                let mut s = state.lock_state();
                if s.ftp
                    .removing(&TaskId::from(self.owner.origin.task_id.clone()))
                {
                    return Err(Failure::Removing);
                }
                s.core
                    .fail_ftp_recovery(
                        &prepared.recovery_snapshot(),
                        "FTP publication failed; verify destination and staging identities",
                    )
                    .map_err(|_| {
                        Failure::Unresolved("FTP publication failed without a durable disposition")
                    })?;
                refresh_http_bandwidth(&s);
                return Ok(Settlement::Failed);
            }
        };
        let mut s = state.lock_state();
        s.core
            .complete_ftp_publication(&published)
            .map_err(|_| Failure::Unresolved("FTP published file awaits durable completion"))?;
        s.namespace.complete_staging(&published).map_err(|_| {
            Failure::Unresolved("FTP published file still requires namespace protection")
        })?;
        refresh_http_bandwidth(&s);
        Ok(Settlement::Completed)
    }
}

fn settle(owner: &Owner, state: &Arc<Mutex<ServerState>>, outcome: Settlement) {
    {
        let mut s = state.lock_state();
        let id = TaskId::from(owner.origin.task_id.clone());
        if !s.ftp.removing(&id) {
            match outcome {
                Settlement::Completed => s
                    .namespace
                    .remove_staging_protections(&owner.origin.operation_id),
                Settlement::Paused | Settlement::Failed => {
                    s.namespace.deactivate_staging(&owner.origin.operation_id)
                }
                Settlement::Removing | Settlement::Unresolved => {}
            }
        }
        let mut joined = owner.joined.0.lock().unwrap();
        *joined = Some(outcome);
        owner.joined.1.notify_all();
    }
    if matches!(
        outcome,
        Settlement::Completed | Settlement::Failed | Settlement::Paused
    ) {
        kick_transfer_dispatch(state)
    }
}
