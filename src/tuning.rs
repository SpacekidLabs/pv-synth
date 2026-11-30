//! MTS-ESP client ownership. Registration belongs outside the audio callback;
//! queries use the SDK's shared tuning tables without allocating or locking.
use std::ffi::{c_char, c_void};
use std::ptr::NonNull;

/// Channel for notes that don't come from MIDI.
pub const NO_CHANNEL: i8 = -1;

pub trait TuningSource: Send {
    fn frequency(&mut self, note: u8, channel: i8) -> f64;
    fn should_filter(&mut self, note: u8, channel: i8) -> bool;
    fn connected(&mut self) -> bool;
}

extern "C" {
    fn MTS_RegisterClient() -> *mut c_void;
    fn MTS_DeregisterClient(client: *mut c_void);
    fn MTS_NoteToFrequency(client: *mut c_void, note: c_char, channel: i8) -> f64;
    fn MTS_ShouldFilterNote(client: *mut c_void, note: c_char, channel: i8) -> bool;
    fn MTS_HasMaster(client: *mut c_void) -> bool;
}

pub struct MtsClient(NonNull<c_void>);

// The client has no thread affinity. Ownership moves into the audio callback;
// all queries require exclusive access and the pointer is never shared with UI.
unsafe impl Send for MtsClient {}

impl MtsClient {
    pub fn new() -> Option<Self> {
        // SAFETY: SDK constructor returns an owned opaque client.
        NonNull::new(unsafe { MTS_RegisterClient() }).map(Self)
    }
}

impl TuningSource for MtsClient {
    fn frequency(&mut self, note: u8, channel: i8) -> f64 {
        // SAFETY: live, exclusively owned client; engine validates MIDI bounds.
        unsafe { MTS_NoteToFrequency(self.0.as_ptr(), note as c_char, channel) }
    }
    fn should_filter(&mut self, note: u8, channel: i8) -> bool {
        // SAFETY: same ownership and MIDI bounds as frequency().
        unsafe { MTS_ShouldFilterNote(self.0.as_ptr(), note as c_char, channel) }
    }
    fn connected(&mut self) -> bool {
        // SAFETY: live client, accessed only by its owner.
        unsafe { MTS_HasMaster(self.0.as_ptr()) }
    }
}

impl Drop for MtsClient {
    fn drop(&mut self) {
        // SAFETY: this is the sole owner and deregistration happens exactly once.
        unsafe { MTS_DeregisterClient(self.0.as_ptr()) }
    }
}

/// How far the master's frequency for a note is from equal temperament, as a ratio.
/// 1 for frequencies that make no sense.
pub fn retuning(frequency: f64, note: u8) -> f32 {
    let equal = 440.0 * 2f64.powf((note as f64 - 69.0) / 12.0);
    let ratio = (frequency / equal) as f32;
    if ratio.is_finite() && ratio > 0.0 {
        ratio
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_master_frequencies_fall_back() {
        for frequency in [f64::NAN, f64::INFINITY, -1.0, 0.0, f64::MAX] {
            assert_eq!(retuning(frequency, 69), 1.0);
        }
        assert_eq!(retuning(432.0, 69), (432.0 / 440.0) as f32);
    }

    #[test]
    fn official_sdk_client_lifecycle_and_queries() {
        // Read-only integration check: does not register or alter a master.
        let mut client = MtsClient::new().expect("MTS client allocation failed");
        for channel in [0, 15, NO_CHANNEL] {
            for note in [0, 60, 69, 127] {
                let _ = client.should_filter(note, channel);
                let frequency = client.frequency(note, channel);
                assert!(frequency.is_finite() && frequency > 0.0);
            }
        }
    }
}
