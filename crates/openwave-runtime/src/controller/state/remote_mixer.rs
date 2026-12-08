use super::*;

impl Controller {
    pub(super) fn remote_mixer_command(
        &self,
        request: MixerRequest,
        protected: &WaveCastLoopProtection,
    ) -> Result<AppCommand> {
        Ok(match request {
            MixerRequest::Snapshot => {
                return Err(OperationError::invalid("A mixer snapshot is read-only"));
            }
            MixerRequest::SetSendLevel { source, mix, level } => {
                let level = send_level(level)?;
                check_return(protected, &source, &mix, level)?;
                AppCommand::SetCell {
                    muted: self.effective_cell(&source, &mix).muted,
                    source,
                    mix,
                    level,
                    timing: EditTiming::Immediate,
                }
            }
            MixerRequest::SetSendMute { source, mix, muted } => {
                let current = self.effective_cell(&source, &mix);
                check_return(protected, &source, &mix, current.volume)?;
                AppCommand::SetCellMute { source, mix, muted }
            }
            MixerRequest::SetMasterLevel { mix, level } => AppCommand::SetMaster {
                muted: self
                    .store
                    .matrix
                    .value()
                    .volumes
                    .get(&mix)
                    .is_some_and(|master| master.muted),
                mix,
                level,
            },
            MixerRequest::SetMasterMute { mix, muted } => AppCommand::SetMaster {
                level: self
                    .store
                    .matrix
                    .value()
                    .volumes
                    .get(&mix)
                    .map_or(1.0, |master| master.volume),
                mix,
                muted,
            },
            MixerRequest::CreateSource { name, application } => {
                let mut source = Source::new(label(&name, "channel name")?, SourceKind::App);
                if let Some(application) = application {
                    source.match_app_names = vec![label(&application, "application name")?];
                }
                AppCommand::AddSource { source }
            }
            MixerRequest::CreateMix { name } => AppCommand::AddMix {
                mix: Mix::new(label(&name, "mix name")?),
            },
        })
    }
}

fn check_return(
    protected: &WaveCastLoopProtection,
    source: &SourceId,
    mix: &MixId,
    level: f64,
) -> Result<()> {
    if level > 0.0 && protected.receives.contains(source) && protected.sends.contains(mix) {
        return Err(OperationError::invalid(
            "A received Wave Cast channel cannot be routed back to the same peer",
        ));
    }
    Ok(())
}

fn label(value: &str, field: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return Err(OperationError::invalid(format!("Enter a valid {field}")));
    }
    Ok(value.into())
}
