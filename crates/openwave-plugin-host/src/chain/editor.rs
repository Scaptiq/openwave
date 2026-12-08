//! Owner-thread controls for the same plugin instances that process live audio.

use super::{Chain, Instance, PluginState, Result};
use std::sync::Arc;
use vst3_host::{
    AudioBuffers,
    plugin::{HostNotification, ParameterEditKind},
    window::PluginWindow,
};

pub(super) struct LiveEditor {
    index: usize,
    window: PluginWindow,
}

impl Chain {
    fn active_entry(&mut self, entry_id: &str) -> Result<(usize, &mut Instance)> {
        let (index, (_, instance)) = self
            .entries
            .iter_mut()
            .enumerate()
            .find(|(_, (entry, _))| entry.id == entry_id)
            .ok_or("Unknown live plugin instance")?;
        Ok((
            index,
            instance.as_mut().ok_or("The live plugin is bypassed")?,
        ))
    }

    /// The stable instance ID of the currently attached editor, if any.
    pub fn editor_entry(&self) -> Option<&str> {
        self.editor
            .as_ref()
            .map(|editor| self.entries[editor.index].0.id.as_str())
    }

    /// Attach the native editor for an active instance in this worker.
    pub fn open_editor(&mut self, entry_id: &str) -> Result<()> {
        if let Some(current) = self.editor_entry() {
            return if current == entry_id {
                Ok(())
            } else {
                Err("Close the current plugin editor before opening another".into())
            };
        }
        let (index, instance) = self.active_entry(entry_id)?;
        if std::env::var_os("DISPLAY").is_none_or(|value| value.is_empty()) {
            return Err("This VST3 editor needs an X11 or Xwayland display".into());
        }
        let mut window = PluginWindow::new(Arc::clone(&instance.plugin));
        instance.used_editor = true;
        window.open()?;
        self.editor = Some(LiveEditor { index, window });
        Ok(())
    }

    /// Detach the matching editor. Closing an already closed active instance is harmless.
    pub fn close_editor(&mut self, entry_id: &str) -> Result<()> {
        let (index, _) = self.active_entry(entry_id)?;
        if let Some(editor) = &self.editor {
            if editor.index != index {
                return Err("Another plugin instance owns the open editor".into());
            }
            drop(self.editor.take());
        }
        Ok(())
    }

    /// Pump the native window and plugin control callbacks between audio blocks.
    /// A native close detaches the view and returns its stable instance ID.
    /// A failed plugin restart ends the worker rather than continuing with stale
    /// PipeWire format or latency.
    pub fn service_editor(&mut self) -> Result<Option<String>> {
        let mut closed = None;
        if let Some(editor) = &self.editor {
            let finished = match editor.window.service_platform_events() {
                Ok(()) => {
                    // The view can have input events pending on its own X11
                    // connection even after the host receives a close request.
                    if let Some(instance) = &self.entries[editor.index].1 {
                        instance.plugin().service_run_loop();
                    }
                    editor.window.closed_by_user()
                }
                Err(error) => {
                    eprintln!("VST3 editor window closed after an X11 error: {error}");
                    true
                }
            };
            if finished {
                closed = Some(self.entries[editor.index].0.id.clone());
                drop(self.editor.take());
            }
        }
        // Previously opened views can leave asynchronous messages behind after detach.
        for (entry, instance) in &mut self.entries {
            if let Some(instance) = instance
                && instance.used_editor
            {
                instance
                    .service_live_control()
                    .map_err(|error| format!("VST3 instance {}: {error}", entry.id))?;
            }
        }
        Ok(closed)
    }

    /// Capture the exact active instance, whether or not its editor is attached.
    /// Let pending gestures reach the processor naturally while a view is open.
    /// After detach, use the VST3 zero-sample flush when the graph is idle so a
    /// saved state cannot contain new controller values with old DSP values.
    pub fn capture_state(&mut self, entry_id: &str) -> Result<Option<PluginState>> {
        let attached = self.editor_entry() == Some(entry_id);
        let channels = self.channels;
        let rate = self.sample_rate as f64;
        let (_, instance) = self.active_entry(entry_id)?;
        instance.observe_parameter_edits();
        if instance.awaiting_audio {
            if attached {
                return Ok(None);
            }
            let mut flush = AudioBuffers::new(channels, channels, 0, rate);
            instance.plugin().process_audio(&mut flush)?;
            instance.awaiting_audio = false;
        }
        instance.snapshot_state().map(Some)
    }
}

impl Instance {
    fn observe_parameter_edits(&mut self) {
        // vst3-host separately queues performEdit values for the next process block.
        // Draining this gesture log never consumes that processor queue.
        let received_values = self
            .plugin()
            .take_parameter_edits()
            .into_iter()
            .any(|edit| edit.kind == ParameterEditKind::ValueChange);
        self.awaiting_audio |= received_values;
    }

    fn service_live_control(&mut self) -> Result<()> {
        let parameter_values_changed = {
            let mut plugin = self.plugin();
            let restart = plugin.service_host_requests()?;
            if restart.reload_component() || restart.io_changed() {
                return Err("The plugin requested reloading or a change to its audio buses".into());
            }
            if restart.latency_changed() && plugin.latency_samples() != self.initial_latency {
                return Err("The plugin changed its published audio latency".into());
            }
            for notification in plugin.take_host_notifications() {
                if let HostNotification::ContextMenuRequested { menu_id, .. } = notification {
                    // This standalone editor has no host-rendered context menu. Release
                    // the registered targets while allowing native plugin menus to work.
                    let _ = plugin.dismiss_context_menu(menu_id);
                }
            }
            let _ = plugin.take_data_exchange_blocks();
            restart.param_values_changed()
        };
        self.awaiting_audio |= parameter_values_changed;
        self.observe_parameter_edits();
        Ok(())
    }
}
