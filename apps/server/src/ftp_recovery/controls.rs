use super::*;

fn busy() -> RpcErrorObject {
    RpcErrorObject::invalid_params("FTP publication recovery is busy or unavailable")
}

pub(crate) enum FtpControlRoute {
    Legacy,
    Handled(Option<RpcResponse>),
    Execute(FtpControlAction),
}
pub(crate) fn route_control(s: &ServerState, request: &RpcRequest, id: &TaskId) -> FtpControlRoute {
    let disposition = (|| {
        let typed = s
            .core
            .repository
            .has_ftp_provenance(id)
            .map_err(storage_error)?;
        if !typed
            && !s.ftp.observed(id)
            && !s.core.repository.has_origin(id).map_err(storage_error)?
        {
            return Ok(FtpControlRoute::Legacy);
        }
        if let Some(diagnostic) = s.ftp.rejected.get(id) {
            return Err(RpcErrorObject::invalid_params(diagnostic.clone()));
        }
        let origin = s
            .core
            .repository
            .active_origin(id)
            .map_err(storage_error)?
            .filter(|o| o.task_id == id.as_str())
            .ok_or_else(|| RpcErrorObject::invalid_params("invalid FTP publication origin"))?;
        if s.ftp.removing.contains_key(id) {
            return Err(busy());
        }
        let Some(registration) = s.ftp.active.get(id) else {
            let reason = if s.ftp.pending(id) {
                "FTP publication is waiting for a scheduler slot and parent lease"
            } else {
                "FTP transfer unavailable. Metadata creation only"
            };
            return Err(RpcErrorObject::invalid_params(reason));
        };
        if origin != registration.worker.origin {
            return Err(busy());
        }
        if let Some(detail) = &registration.unresolved_diagnostic {
            return Err(RpcErrorObject::internal_error(detail.clone()));
        }
        if registration.joined {
            return Err(RpcErrorObject::internal_error(
                "FTP recovery worker exited with an unresolved durable disposition",
            ));
        }
        if registration.terminal || !matches!(request.method.as_str(), "task.pause" | "task.resume")
        {
            return Err(busy());
        }
        Ok(FtpControlRoute::Execute(FtpControlAction {
            worker: registration.worker.clone(),
            id: id.clone(),
            request: request.clone(),
        }))
    })();
    disposition.unwrap_or_else(|e| FtpControlRoute::Handled(reply_error(request, e)))
}

impl FtpControlAction {
    fn current<'a>(&self, s: &'a ServerState) -> Result<&'a Registration, RpcErrorObject> {
        if s.ftp.removing.contains_key(&self.id) {
            return Err(busy());
        }
        if s.core
            .repository
            .active_origin(&self.id)
            .map_err(storage_error)?
            .as_ref()
            != Some(&self.worker.origin)
        {
            return Err(busy());
        }
        s.ftp
            .active
            .get(&self.id)
            .filter(|r| !r.joined && !r.terminal && Arc::ptr_eq(&r.worker, &self.worker))
            .ok_or_else(busy)
    }
    pub(crate) fn execute(self, state: &Arc<Mutex<ServerState>>) -> Option<RpcResponse> {
        let serialize = self.worker.serialize.lock().unwrap();
        let pause = self.request.method == "task.pause";
        let result = if pause {
            self.pause(state)
        } else {
            self.resume(state)
        };
        drop(serialize);
        match result {
            Ok(value) => reply_bool(&self.request, value),
            Err(e) => reply_error(&self.request, e),
        }
    }
    fn pause(&self, state: &Arc<Mutex<ServerState>>) -> Result<bool, RpcErrorObject> {
        if self.current(&state.lock_state())?.paused.is_some() {
            return Ok(true);
        }
        if !self.worker.control.request_pause().map_err(|_| busy())? {
            return Err(busy());
        }
        let result = (|| {
            let mut s = state.lock_state();
            let fence = self.current(&s)?.downloading.clone();
            let paused = s.core.pause_ftp_recovery(&fence).map_err(core_error)?;
            s.ftp.active.get_mut(&self.id).unwrap().paused = Some(paused);
            refresh_http_bandwidth(&s);
            Ok(true)
        })();
        if result.is_err() {
            let _ = self.worker.control.resume();
        } else {
            kick_transfer_dispatch(state);
        }
        result
    }
    fn resume(&self, state: &Arc<Mutex<ServerState>>) -> Result<bool, RpcErrorObject> {
        {
            let mut s = state.lock_state();
            let r = self.current(&s)?;
            let Some(paused) = r.paused.clone() else {
                return Ok(false);
            };
            let downloading = r.downloading.clone();
            if !s
                .core
                .resume_ftp_recovery(&paused, &downloading)
                .map_err(core_error)?
            {
                return Ok(false);
            }
            s.ftp.active.get_mut(&self.id).unwrap().paused = None;
            refresh_http_bandwidth(&s);
        }
        self.worker.control.resume().map_err(|_| busy())?;
        Ok(true)
    }
}

pub(crate) fn begin_remove(
    s: &mut ServerState,
    origin: &OriginRecord,
) -> Result<FtpRemovalFence, RpcErrorObject> {
    let id = TaskId::from(origin.task_id.clone());
    if s.namespace.mutation_busy(&id)
        || s.ftp
            .prefixes
            .get(&id)
            .is_some_and(|p| p.attempt().binding().operation_id != origin.operation_id)
        || s.ftp.removing.get(&id).is_some_and(|o| o != origin)
        || s.ftp
            .active
            .get(&id)
            .is_some_and(|r| r.worker.origin != *origin)
        || s.ftp
            .pending
            .get(&id)
            .is_some_and(|p| p.candidate.operation_id() != origin.operation_id)
    {
        return Err(busy());
    }
    let network = s.ftp.network.begin_remove(origin)?;
    s.ftp.removing.insert(id.clone(), origin.clone());
    Ok(FtpRemovalFence {
        origin: origin.clone(),
        network,
        worker: s.ftp.active.get(&id).map(|r| r.worker.clone()),
    })
}
impl FtpRemovalFence {
    pub(crate) fn origin(&self) -> &OriginRecord {
        &self.origin
    }
    pub(crate) fn cancel_and_wait(&self, deadline: Instant) -> Result<(), RpcErrorObject> {
        if let Some(network) = &self.network {
            network.cancel_and_wait(deadline)?;
        }
        let Some(worker) = &self.worker else {
            return Ok(());
        };
        // The owner can block delivering cancellation under the decision lock.
        // The caller only waits on this independent actual-join receipt.
        if !worker.cancel_sent.swap(true, Ordering::AcqRel) {
            let _ = worker.messages.send(OwnerMessage::Cancel);
        }
        let joined = worker.joined.0.lock().unwrap();
        let (joined, _) = worker
            .joined
            .1
            .wait_timeout_while(
                joined,
                deadline.saturating_duration_since(Instant::now()),
                |joined| !*joined,
            )
            .unwrap();
        if *joined {
            Ok(())
        } else {
            Err(RpcErrorObject::invalid_params(
                "FTP worker did not exit before removal deadline; retry removal",
            ))
        }
    }
}
