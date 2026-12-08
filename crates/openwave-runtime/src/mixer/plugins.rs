//! One supervised native chain per input, after built-in DSP and before mix sends.
use super::*;
use openwave_core::plugins::validate_chain;

mod editor;
mod microphone;
use editor::Endpoint;
pub use editor::LivePluginSession;
pub(super) use editor::ReadyEditor;
pub(super) use microphone::MicrophoneFx;

pub(super) fn same_chain(left: &[PluginEntry], right: &[PluginEntry]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(left, right)| {
            left.id == right.id
                && left.module == right.module
                && left.class_id == right.class_id
                && left.bypassed == right.bypassed
                && left.parameters == right.parameters
                && left.state == right.state
        })
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Spec {
    raw: NodeIdentity,
    entries: Arc<[PluginEntry]>,
}
pub(super) struct RunningChain {
    child: Box<dyn RoutingChild>,
    _request: tempfile::NamedTempFile,
    spec: Spec,
    owner: String,
    started: Instant,
    editor: Option<Arc<Endpoint>>,
}
impl Drop for RunningChain {
    fn drop(&mut self) {
        if let Some(editor) = &self.editor {
            editor.retire();
        }
    }
}
fn capture_name(id: &SourceId) -> String {
    format!("{}_vst3", effects::fx_node_name(id))
}

pub(super) fn worker_name(id: &SourceId, kind: SourceKind) -> String {
    let name = capture_name(id);
    if kind == SourceKind::Device {
        format!("{name}_worker")
    } else {
        name
    }
}
impl Reconciler {
    pub(super) fn drop_plugins(&mut self, id: &SourceId) -> Result<()> {
        if let Some(ready) = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .plugin_endpoints
            .remove(id)
        {
            ready.retire();
        }
        if let Some(chain) = self.plugins.get_mut(id) {
            if let Some(editor) = &chain.editor {
                editor.retire();
            }
            chain.child.terminate()?;
        }
        self.plugins.remove(id);
        Ok(())
    }
    pub(super) fn sync_plugins(
        &mut self,
        graph: &mut GraphSnapshot,
        errors: &mut Vec<OperationIssue>,
        effective: &mut HashMap<SourceId, Option<NodeIdentity>>,
    ) -> Result<HashMap<SourceId, NodeIdentity>> {
        let desired = self.desired.clone();
        let mut wanted = HashSet::new();
        let mut microphone_feeds = HashMap::new();
        for (id, source) in &desired.sources {
            let active = source.plugins.iter().any(|entry| !entry.bypassed);
            // Keep the app-facing microphone capture source available for a
            // configured hardware chain while every VST instance is bypassed.
            // The empty worker chain is a dry pass-through; internal mix sends
            // continue to use their existing upstream node below.
            let publish_dry_capture =
                !active && source.kind == SourceKind::Device && !source.plugins.is_empty();
            if !active && !publish_dry_capture {
                continue;
            }
            // Active plugin chains fail closed for every mix send until the
            // processed node and its input link are both available.
            let upstream = effective.get(id).cloned();
            if active {
                effective.insert(id.clone(), None);
            }
            let raw = match upstream {
                Some(raw) => raw,
                None if source.kind == SourceKind::App => {
                    let name = routing::source_sink_name(id);
                    self.sinks.get(&name).and_then(|handle| {
                        graph
                            .owned(&name, &handle.owner)
                            .filter(|node| {
                                handle.cookie == graph.cookie
                                    && number(node.properties.get("pulse.module.id"))
                                        == Some(handle.module)
                                    && graph.sinks.contains_key(&name)
                            })
                            .map(|node| node.identity.clone())
                    })
                }
                None => {
                    let captures: Vec<_> = graph
                        .captures
                        .iter()
                        .filter(|capture| capture.node_name == source.node_name)
                        .collect();
                    if captures.len() == 1 {
                        match effects::capture_channels(captures[0].channels) {
                            Ok(_) => Some(captures[0].identity.clone()),
                            Err(error) => {
                                errors.push(issue(format!("plugins:{id}"), error));
                                None
                            }
                        }
                    } else {
                        None
                    }
                }
            };
            let Some(raw) = raw else { continue };
            if let Err(error) = validate_chain(&source.plugins) {
                errors.push(issue(format!("plugins:{id}"), error));
                continue;
            }
            wanted.insert(id.clone());
            // Display names belong to the saved/UI configuration, not the
            // processing identity. Renaming must preserve the live worker,
            // its opaque runtime state and every downstream audio link.
            let mut entries = source.plugins.clone();
            for entry in &mut entries {
                entry.name.clear();
            }
            let spec = Spec {
                raw,
                entries: entries.into(),
            };
            let mut replace = false;
            if let Some(chain) = self.plugins.get_mut(id) {
                if chain
                    .editor
                    .as_ref()
                    .is_some_and(|editor| !editor.is_current())
                    || !chain.child.running()?
                {
                    replace = true;
                } else if chain.spec != spec {
                    if chain.spec.raw == spec.raw
                        && chain.editor.as_ref().is_some_and(|editor| {
                            editor.adopt_capture(&chain.spec.entries, &spec.entries)
                        })
                    {
                        chain.spec = spec.clone();
                    } else {
                        replace = true;
                    }
                }
            }
            if replace {
                self.drop_plugins(id)?;
                self.microphone_followup |= source.kind == SourceKind::Device;
            }
            let name = worker_name(id, source.kind);
            if !self.plugins.contains_key(id) {
                if self
                    .plugin_retry
                    .get(id)
                    .is_some_and(|(old, deadline)| old == &spec && Instant::now() < *deadline)
                {
                    errors.push(issue(
                        format!("plugins:{id}"),
                        "Plugin chain unavailable; retrying shortly",
                    ));
                    continue;
                }
                if graph.names.contains_key(&name) {
                    errors.push(issue(
                        format!("plugins:{id}"),
                        "Existing unowned plugin node blocks startup",
                    ));
                    continue;
                }
                self.plugin_retry
                    .insert(id.clone(), (spec.clone(), Instant::now() + FX_RETRY));
                let owner = uuid::Uuid::new_v4().simple().to_string();
                let started = (|| -> Result<RunningChain> {
                    let mut request = tempfile::Builder::new()
                        .prefix("openwave-plugins-")
                        .suffix(".json")
                        .tempfile()?;
                    // Mono sources are duplicated by link_nodes into this stereo chain.
                    // The worker rejects an incompatible graph rate instead of pitch-shifting.
                    {
                        let mut output = std::io::BufWriter::new(&mut request);
                        crate::plugins::write_live_request(&mut output, &spec.entries, false)?;
                        output.flush()?;
                    }
                    let (child, control) = self.backend.spawn_plugins_with_control(
                        request.path(),
                        &name,
                        &owner,
                        "OpenWave VST3",
                    )?;
                    Ok(RunningChain {
                        child,
                        _request: request,
                        spec: spec.clone(),
                        owner,
                        started: Instant::now(),
                        editor: control.map(|socket| Arc::new(Endpoint::new(socket))),
                    })
                })();
                match started {
                    Ok(chain) => {
                        self.plugins.insert(id.clone(), chain);
                        self.microphone_followup |= source.kind == SourceKind::Device;
                    }
                    Err(error) => {
                        errors.push(issue(format!("plugins:{id}"), error));
                        continue;
                    }
                }
            }
            let chain = self.plugins.get(id).expect("started plugin chain");
            let expired = chain.started.elapsed() > FX_RETRY;
            let editor = chain.editor.clone();
            let node = graph
                .owned(&name, &chain.owner)
                .map(|node| node.identity.clone());
            // A newly requested upstream link is not proof of an exclusive
            // feed for an application-facing capture.
            let microphone_ready = source.kind == SourceKind::Device
                && graph.identity(&spec.raw).is_some_and(|raw| {
                    node.as_ref()
                        .and_then(|id| graph.identity(id))
                        .is_some_and(|worker| graph.has_exclusive_feed(raw.id, worker.id))
                });
            let link_count = graph.links.len();
            let health = match node {
                Some(node) => self
                    .link_nodes(graph, &spec.raw, &node)
                    .map(|linked| linked.then_some(node)),
                None => Ok(None),
            };
            self.microphone_followup |=
                source.kind == SourceKind::Device && graph.links.len() > link_count;
            match health {
                Ok(Some(node)) => {
                    if let Some(editor) = editor {
                        let mut control = self
                            .shared
                            .control
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        if !control.stopped {
                            control
                                .plugin_endpoints
                                .insert(id.clone(), ReadyEditor::new(editor, spec.entries.clone()));
                        }
                    }
                    if microphone_ready {
                        microphone_feeds.insert(id.clone(), node.clone());
                    }
                    if active {
                        effective.insert(id.clone(), Some(node));
                    }
                }
                other => {
                    self.shared
                        .control
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .plugin_endpoints
                        .remove(id);
                    errors.push(issue(
                        format!("plugins:{id}"),
                        match other {
                            Err(error) => error.to_string(),
                            _ => "Plugin chain starting or input link unavailable".into(),
                        },
                    ));
                    if expired {
                        self.drop_plugins(id)?;
                    }
                }
            }
        }
        for id in self
            .plugins
            .keys()
            .filter(|id| !wanted.contains(*id))
            .cloned()
            .collect::<Vec<_>>()
        {
            self.drop_plugins(&id)?;
        }
        self.plugin_retry.retain(|id, _| wanted.contains(id));
        Ok(microphone_feeds)
    }
}
