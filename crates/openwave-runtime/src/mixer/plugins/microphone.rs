//! Stable application-facing captures for hardware VST chains.
use super::{capture_name, *};

pub(in crate::mixer) struct MicrophoneFx {
    child: Box<dyn RoutingChild>,
    owner: String,
    /// The worker permitted to feed this intake, including links still
    /// visible in a snapshot taken just before that worker was stopped.
    feed: Option<NodeIdentity>,
    muted: Option<(NodeIdentity, bool)>,
    missing: u8,
}

impl Reconciler {
    pub(in crate::mixer) fn drop_microphone_fx(&mut self, id: &SourceId) -> Result<()> {
        if let Some(capture) = self.microphone_fx.get_mut(id) {
            capture.child.terminate()?;
        }
        self.microphone_fx.remove(id);
        Ok(())
    }

    pub(in crate::mixer) fn sync_microphone_fx(
        &mut self,
        graph: &mut GraphSnapshot,
        feeds: &HashMap<SourceId, NodeIdentity>,
        errors: &mut Vec<OperationIssue>,
    ) {
        let desired = self.desired.clone();
        let configured =
            |source: &Source| source.kind == SourceKind::Device && !source.plugins.is_empty();
        for id in self
            .microphone_fx
            .keys()
            .filter(|id| !desired.sources.get(*id).is_some_and(configured))
            .cloned()
            .collect::<Vec<_>>()
        {
            if let Err(error) = self.drop_microphone_fx(&id) {
                errors.push(issue(format!("microphone-fx:{id}"), error));
            }
        }
        for (id, source) in desired
            .sources
            .iter()
            .filter(|(_, source)| configured(source))
        {
            if let Err(error) = self.update_microphone_fx(graph, id, source, feeds.get(id)) {
                errors.push(issue(format!("microphone-fx:{id}"), error));
            }
        }
    }

    fn update_microphone_fx(
        &mut self,
        graph: &mut GraphSnapshot,
        id: &SourceId,
        source: &Source,
        feed: Option<&NodeIdentity>,
    ) -> Result<()> {
        let name = capture_name(id);
        let intake_name = format!("{name}_cap");
        if let Some(capture) = self.microphone_fx.get_mut(id)
            && !capture.child.running()?
        {
            self.drop_microphone_fx(id)?;
        }
        let Some(capture) = self.microphone_fx.get_mut(id) else {
            if graph.names.contains_key(&name) || graph.names.contains_key(&intake_name) {
                return Err(identity_error(format!(
                    "Existing unowned MicrophoneFX route {name}"
                )));
            }
            let owner = uuid::Uuid::new_v4().simple().to_string();
            let description = format!("OpenWave MicrophoneFX ({})", source.name);
            let child = self
                .backend
                .spawn_loopback(&name, &owner, Some(&description))?;
            self.microphone_fx.insert(
                id.clone(),
                MicrophoneFx {
                    child,
                    owner,
                    feed: None,
                    muted: None,
                    missing: 0,
                },
            );
            self.microphone_followup = true;
            return Ok(());
        };
        let (Some(_), Some(intake)) = (
            graph.owned(&name, &capture.owner),
            graph.owned(&intake_name, &capture.owner),
        ) else {
            capture.missing = capture.missing.saturating_add(1);
            if capture.missing >= 3 {
                self.drop_microphone_fx(id)?;
            }
            return Ok(());
        };
        capture.missing = 0;
        let intake_identity = intake.identity.clone();
        let intake_id = intake.id;
        let previous = capture
            .feed
            .as_ref()
            .and_then(|worker| graph.identity(worker))
            .map(|worker| graph.mapped_links(worker.id, intake_id))
            .unwrap_or_default();
        let incoming: Vec<_> = graph.incoming_links(intake_id).collect();
        if incoming.iter().any(|edge| !previous.contains(edge)) {
            // Only our child is affected. Foreign PipeWire links must never be
            // disconnected by a stale global link or port id.
            self.drop_microphone_fx(id)?;
            return Err(identity_error(format!(
                "Unexpected input to MicrophoneFX route {name}"
            )));
        }
        let ready = feed
            .and_then(|worker| graph.identity(worker))
            .is_some_and(|worker| graph.has_exclusive_feed(worker.id, intake_id));
        let shared = self.shared.clone();
        let control = shared.control.lock().unwrap_or_else(|p| p.into_inner());
        let current = !control.stopped
            && self.revision == Some(control.revision)
            && control
                .desired
                .as_ref()
                .is_some_and(|desired| Arc::ptr_eq(desired, &self.desired));
        let mute = !ready || !current;
        if capture.muted.as_ref() != Some(&(intake_identity.clone(), mute))
            || intake.muted.is_some_and(|observed| observed != mute)
        {
            // Leave volume and mute on the public recording source under the
            // user's control. Silence the private loopback intake instead.
            if let Err(error) = self.backend.set_level(intake_id, 1.0, mute) {
                drop(control);
                self.drop_microphone_fx(id)?;
                return Err(error);
            }
            capture.muted = Some((intake_identity.clone(), mute));
        }
        drop(control);

        if current
            && !ready
            && let Some(feed) = feed
        {
            // Terminating the old worker removes its links. Until a fresh
            // observation confirms that, keep the same public source silent.
            if incoming.is_empty() || capture.feed.as_ref() == Some(feed) {
                capture.feed = Some(feed.clone());
                let link_count = graph.links.len();
                let linked = self.link_nodes(graph, feed, &intake_identity);
                self.microphone_followup |= graph.links.len() > link_count;
                linked?;
            }
        }
        Ok(())
    }
}
