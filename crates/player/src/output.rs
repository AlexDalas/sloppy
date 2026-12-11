//! Where the sound goes: the speakers (rodio/cpal) or, in tests, nowhere.

use crate::stream::GaplessSource;

#[derive(Debug, thiserror::Error)]
pub enum OutputError {
    #[error("no sound device could be opened: {0}")]
    NoDevice(String),
}

/// An audio device the player's endless stream is attached to once.
pub trait AudioOutput: Send + 'static {
    fn attach(&mut self, source: GaplessSource) -> Result<(), OutputError>;
}

/// The default sound device. Opened when the player starts.
#[derive(Default)]
pub struct DeviceOutput {
    sink: Option<rodio::MixerDeviceSink>,
}

impl AudioOutput for DeviceOutput {
    fn attach(&mut self, source: GaplessSource) -> Result<(), OutputError> {
        let mut sink = rodio::DeviceSinkBuilder::open_default_sink()
            .map_err(|e| OutputError::NoDevice(e.to_string()))?;
        sink.log_on_drop(false);
        // Convert to the card's rate ourselves (rodio's converter clicks).
        let rate = sink.config().sample_rate().get();
        sink.mixer().add(source.at_rate(rate));
        self.sink = Some(sink);
        Ok(())
    }
}

/// For tests: keeps the source so the test can pull samples itself.
#[derive(Default, Clone)]
pub struct ManualOutput {
    pub source: std::sync::Arc<std::sync::Mutex<Option<GaplessSource>>>,
}

impl AudioOutput for ManualOutput {
    fn attach(&mut self, source: GaplessSource) -> Result<(), OutputError> {
        if let Ok(mut s) = self.source.lock() {
            *s = Some(source);
        }
        Ok(())
    }
}
