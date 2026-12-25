//! HID transport abstraction and in-memory mock transport.

use crate::StreamDeckError;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// Raw HID report channel used by physical decks (platform HID backend) and
/// virtual decks (in-memory transport).
pub trait HidTransport: Send {
    /// Send a single output report. The buffer includes the report ID as its first byte.
    fn write_report(&mut self, report: &[u8]) -> Result<(), StreamDeckError>;

    /// Send a single HID feature report. The buffer includes the report ID as its first byte.
    fn write_feature_report(&mut self, data: &[u8]) -> Result<(), StreamDeckError>;

    /// Read a single input report, waiting up to `timeout_ms` milliseconds.
    /// Returns `Ok(None)` when no report arrives before the timeout.
    fn read_report(&mut self, timeout_ms: u64) -> Result<Option<Vec<u8>>, StreamDeckError>;
}

#[derive(Debug, Default)]
struct MemoryTransportState {
    written: Vec<Vec<u8>>,
    written_feature: Vec<Vec<u8>>,
    pending_input: VecDeque<Vec<u8>>,
}

/// In-memory [`HidTransport`] for tests and virtual decks.
///
/// Clones share the same buffers, so a test can keep a handle to inspect
/// written reports or queue input reports while the manager owns the transport.
#[derive(Debug, Clone, Default)]
pub struct MemoryTransport {
    state: Arc<Mutex<MemoryTransportState>>,
}

impl MemoryTransport {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue an input report to be returned by the next [`HidTransport::read_report`].
    pub fn push_input_report(&self, report: impl Into<Vec<u8>>) {
        self.state
            .lock()
            .expect("memory transport lock poisoned")
            .pending_input
            .push_back(report.into());
    }

    /// Snapshot of all output reports written through this transport.
    pub fn written_reports(&self) -> Vec<Vec<u8>> {
        self.state
            .lock()
            .expect("memory transport lock poisoned")
            .written
            .clone()
    }

    /// Remove and return all output reports written so far.
    pub fn take_written_reports(&self) -> Vec<Vec<u8>> {
        std::mem::take(
            &mut self
                .state
                .lock()
                .expect("memory transport lock poisoned")
                .written,
        )
    }

    /// Snapshot of all feature reports written through this transport.
    pub fn written_feature_reports(&self) -> Vec<Vec<u8>> {
        self.state
            .lock()
            .expect("memory transport lock poisoned")
            .written_feature
            .clone()
    }

    /// Remove and return all feature reports written so far.
    pub fn take_written_feature_reports(&self) -> Vec<Vec<u8>> {
        std::mem::take(
            &mut self
                .state
                .lock()
                .expect("memory transport lock poisoned")
                .written_feature,
        )
    }
}

impl HidTransport for MemoryTransport {
    fn write_report(&mut self, report: &[u8]) -> Result<(), StreamDeckError> {
        self.state
            .lock()
            .expect("memory transport lock poisoned")
            .written
            .push(report.to_vec());
        Ok(())
    }

    fn write_feature_report(&mut self, data: &[u8]) -> Result<(), StreamDeckError> {
        self.state
            .lock()
            .expect("memory transport lock poisoned")
            .written_feature
            .push(data.to_vec());
        Ok(())
    }

    fn read_report(&mut self, _timeout_ms: u64) -> Result<Option<Vec<u8>>, StreamDeckError> {
        Ok(self
            .state
            .lock()
            .expect("memory transport lock poisoned")
            .pending_input
            .pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_transport_records_output_and_queues_input() {
        let mut transport = MemoryTransport::new();
        let probe = transport.clone();

        assert_eq!(transport.read_report(10).unwrap(), None);
        transport.write_report(&[0x02, 0x07, 0x01]).unwrap();
        transport.write_report(&[0x02, 0x08]).unwrap();
        probe.push_input_report(vec![0x01, 0x00, 0x01]);
        probe.push_input_report(vec![0x01, 0x00, 0x00]);

        assert_eq!(
            probe.written_reports(),
            vec![vec![0x02, 0x07, 0x01], vec![0x02, 0x08]]
        );
        assert_eq!(
            transport.read_report(0).unwrap(),
            Some(vec![0x01, 0x00, 0x01])
        );
        assert_eq!(
            transport.read_report(0).unwrap(),
            Some(vec![0x01, 0x00, 0x00])
        );
        assert_eq!(transport.read_report(0).unwrap(), None);
        assert_eq!(probe.take_written_reports().len(), 2);
        assert!(probe.written_reports().is_empty());
    }

    #[test]
    fn memory_transport_records_feature_reports_separately() {
        let mut transport = MemoryTransport::new();
        let probe = transport.clone();

        transport.write_report(&[0x02, 0x07]).unwrap();
        transport
            .write_feature_report(&[0x03, 0x08, 50])
            .unwrap();
        transport.write_feature_report(&[0x03, 0x02]).unwrap();

        assert_eq!(probe.written_reports(), vec![vec![0x02, 0x07]]);
        assert_eq!(
            probe.written_feature_reports(),
            vec![vec![0x03, 0x08, 50], vec![0x03, 0x02]]
        );
        assert_eq!(probe.take_written_feature_reports().len(), 2);
        assert!(probe.written_feature_reports().is_empty());
        assert_eq!(probe.written_reports().len(), 1);
    }
}
