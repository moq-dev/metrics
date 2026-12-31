//! Deterministic storage edges used by `tests/sim.rs`.
//!
//! The production driver is deliberately unaware of these faults.  Every operation is
//! single-threaded and consumes one item from a seeded fault plan, which makes a failing
//! seed a complete replay rather than a timing-dependent test.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::native_ffi::disk::LogStore;
use crate::native_ffi::object_store::{ObjectStore, ObjectStoreError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    None,
    Torn,
    Fsync,
    Crash,
    CrashEmpty,
    CrashWhole,
    Transient,
    Race,
    DelayedDelete,
}

#[derive(Debug, Default)]
pub struct State {
    pub files: BTreeMap<String, Vec<u8>>,
    pub objects: BTreeMap<String, Vec<u8>>,
    pub deleted: BTreeMap<String, Vec<u8>>,
    pub writes: u64,
    pub reads: u64,
    pub trace: Vec<String>,
    pub pending_deletes: VecDeque<String>,
    pub down: bool,
    pub last_fault: Option<Fault>,
    faults: VecDeque<Fault>,
    fault_target: Option<String>,
}

#[derive(Clone, Default)]
pub struct FaultWorld(Arc<Mutex<State>>);

impl FaultWorld {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().expect("simulation mutex")
    }

    pub fn arm(&self, faults: impl IntoIterator<Item = Fault>) {
        let mut state = self.state();
        state.faults = faults.into_iter().collect();
        state.fault_target = None;
        state.down = false;
    }

    pub fn arm_for(&self, operation: &str, fault: Fault) {
        let mut state = self.state();
        state.faults = [fault].into_iter().collect();
        state.fault_target = Some(operation.to_owned());
        state.down = false;
    }

    pub fn fault(&self, operation: &str) -> Fault {
        let mut state = self.state();
        if state
            .fault_target
            .as_deref()
            .is_some_and(|target| target != operation)
        {
            return Fault::None;
        }
        let fault = state.faults.pop_front().unwrap_or(Fault::None);
        state.fault_target = None;
        state.last_fault = Some(fault);
        state.trace.push(format!("{operation}:{fault:?}"));
        fault
    }

    fn crash(&self) {
        self.state().down = true;
    }

    pub fn recover(&self) {
        let mut state = self.state();
        state.down = false;
        // Keep staged files. StoreDriver::find_files owns their cleanup, just as
        // a real restart does, so recovery tests exercise that path.
    }

    pub fn show_deleted(&self) {
        let mut state = self.state();
        // Keep tombstone metadata while exposing the bytes.  Purge uses this
        // set to remove every restored superseded generation again.
        let deleted = state.deleted.clone();
        state.objects.extend(deleted);
        state.trace.push("object-store:show-deleted".into());
    }

    pub fn drain_delayed_deletes(&self) {
        let mut state = self.state();
        while let Some(key) = state.pending_deletes.pop_front() {
            state.objects.remove(&key);
        }
    }

    pub fn purge_deleted(&self) {
        let mut state = self.state();
        let deleted = state.deleted.keys().cloned().collect::<Vec<_>>();
        for key in deleted {
            state.objects.remove(&key);
            state.deleted.remove(&key);
        }
    }

    pub fn is_down(&self) -> bool {
        self.state().down
    }

    pub fn last_fault(&self) -> Option<Fault> {
        self.state().last_fault
    }

    fn io_fault(&self, operation: &str) -> io::Result<Fault> {
        if self.is_down() {
            return Err(io::Error::other("simulated SIGKILL"));
        }
        let fault = self.fault(operation);
        if fault == Fault::Transient {
            Err(io::Error::other(format!("simulated {fault:?}")))
        } else {
            Ok(fault)
        }
    }
}

impl LogStore for FaultWorld {
    fn list(&self) -> io::Result<Vec<String>> {
        let fault = self.io_fault("log.list")?;
        if matches!(fault, Fault::Crash | Fault::CrashEmpty | Fault::CrashWhole) {
            self.crash();
            return Err(io::Error::other("simulated SIGKILL"));
        }
        if fault == Fault::Torn {
            return Err(io::Error::other("simulated directory read"));
        }
        Ok(self.state().files.keys().cloned().collect())
    }

    fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        let fault = self.io_fault("log.read")?;
        if matches!(fault, Fault::Crash | Fault::CrashEmpty | Fault::CrashWhole) {
            self.crash();
            return Err(io::Error::other("simulated SIGKILL"));
        }
        if fault == Fault::Torn {
            return Err(io::Error::other("simulated short read"));
        }
        self.state()
            .files
            .get(name)
            .cloned()
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    fn append(&mut self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let fault = self.io_fault("log.append")?;
        let mut state = self.state();
        state.writes += 1;
        let length = match fault {
            Fault::Torn | Fault::Crash => bytes.len() / 2,
            Fault::CrashEmpty => 0,
            _ => bytes.len(),
        };
        state
            .files
            .entry(name.to_owned())
            .or_default()
            .extend_from_slice(&bytes[..length]);
        if matches!(fault, Fault::Crash | Fault::CrashEmpty | Fault::CrashWhole) {
            state.down = true;
            return Err(io::Error::other("simulated SIGKILL"));
        }
        if matches!(fault, Fault::Torn | Fault::Fsync) {
            return Err(io::Error::other(if fault == Fault::Torn {
                "simulated torn append"
            } else {
                "simulated append fsync failure"
            }));
        }
        Ok(())
    }

    fn truncate(&mut self, name: &str, len: u64) -> io::Result<()> {
        let fault = self.io_fault("log.truncate")?;
        let mut state = self.state();
        state.writes += 1;
        if let Some(file) = state.files.get_mut(name) {
            file.truncate(len as usize);
        }
        if matches!(fault, Fault::Crash | Fault::CrashEmpty | Fault::CrashWhole) {
            state.down = true;
            return Err(io::Error::other("simulated SIGKILL"));
        }
        if matches!(fault, Fault::Torn | Fault::Fsync) {
            return Err(io::Error::other(if fault == Fault::Torn {
                "simulated failed truncation"
            } else {
                "simulated truncation fsync failure"
            }));
        }
        Ok(())
    }

    fn replace(&mut self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let operation = if name == "checkpoint" {
            "log.replace.checkpoint"
        } else {
            "log.replace.flush"
        };
        let fault = self.io_fault(operation)?;
        let mut state = self.state();
        state.writes += 1;
        let staged = format!("{name}.tmp");
        match fault {
            Fault::Torn => {
                state
                    .files
                    .insert(staged, bytes[..bytes.len() / 2].to_vec());
                Err(io::Error::other("simulated torn replace"))
            }
            Fault::Fsync => {
                state.files.insert(staged, bytes.to_vec());
                Err(io::Error::other("simulated replace fsync failure"))
            }
            Fault::Crash | Fault::CrashEmpty | Fault::CrashWhole => {
                // The staged file is durable, but SIGKILL interrupts the
                // directory rename.  Recovery must clean this entry.
                let length = if fault == Fault::CrashEmpty {
                    0
                } else {
                    bytes.len()
                };
                state.files.insert(staged, bytes[..length].to_vec());
                state.down = true;
                Err(io::Error::other("simulated SIGKILL"))
            }
            _ => {
                state.files.insert(staged.clone(), bytes.to_vec());
                let staged = state.files.remove(&staged).expect("staged file");
                state.files.insert(name.to_owned(), staged);
                Ok(())
            }
        }
    }

    fn remove(&mut self, name: &str) -> io::Result<()> {
        let fault = self.io_fault("log.remove")?;
        let mut state = self.state();
        state.writes += 1;
        if fault != Fault::Torn {
            state.files.remove(name);
        }
        if matches!(fault, Fault::Crash | Fault::CrashEmpty | Fault::CrashWhole) {
            state.down = true;
            return Err(io::Error::other("simulated SIGKILL"));
        }
        if matches!(fault, Fault::Torn | Fault::Fsync) {
            Err(io::Error::other(if fault == Fault::Torn {
                "simulated failed remove"
            } else {
                "simulated remove fsync failure"
            }))
        } else {
            Ok(())
        }
    }
}

impl ObjectStore for FaultWorld {
    fn put_if_absent(&self, key: &str, bytes: &[u8]) -> Result<bool, ObjectStoreError> {
        let fault = self.io_fault("object.put").map_err(ObjectStoreError::Io)?;
        let mut state = self.state();
        state.writes += 1;
        if fault == Fault::Torn {
            return Err(ObjectStoreError::Io(io::Error::other(
                "simulated partial object",
            )));
        }
        if matches!(fault, Fault::Crash | Fault::CrashEmpty | Fault::CrashWhole) {
            if fault != Fault::CrashEmpty {
                state.objects.insert(key.to_owned(), bytes.to_vec());
            }
            state.down = true;
            return Err(ObjectStoreError::Io(io::Error::other("simulated SIGKILL")));
        }
        if state.objects.contains_key(key) {
            return Ok(false);
        }
        if fault == Fault::Race {
            // A competing writer won the conditional create between the check
            // and the rename.  The visible bytes still have one valid owner.
            state.objects.insert(key.to_owned(), bytes.to_vec());
            return Ok(false);
        }
        state.objects.insert(key.to_owned(), bytes.to_vec());
        if fault == Fault::Fsync {
            return Err(ObjectStoreError::Io(io::Error::other(
                "simulated object fsync failure",
            )));
        }
        Ok(true)
    }

    fn get(&self, key: &str) -> Result<Vec<u8>, ObjectStoreError> {
        let fault = self.io_fault("object.get").map_err(ObjectStoreError::Io)?;
        if matches!(fault, Fault::Crash | Fault::CrashEmpty | Fault::CrashWhole) {
            self.crash();
            return Err(ObjectStoreError::Io(io::Error::other("simulated SIGKILL")));
        }
        self.state().reads += 1;
        if fault == Fault::Race {
            return Err(ObjectStoreError::Io(io::Error::other(
                "simulated read race",
            )));
        }
        self.state()
            .objects
            .get(key)
            .cloned()
            .ok_or(ObjectStoreError::NotFound)
    }

    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
    ) -> Result<Vec<String>, ObjectStoreError> {
        let fault = self.io_fault("object.list").map_err(ObjectStoreError::Io)?;
        if matches!(fault, Fault::Crash | Fault::CrashEmpty | Fault::CrashWhole) {
            self.crash();
            return Err(ObjectStoreError::Io(io::Error::other("simulated SIGKILL")));
        }
        if fault == Fault::Torn {
            return Err(ObjectStoreError::Io(io::Error::other(
                "simulated list error",
            )));
        }
        let is_visible = |key: &&String| {
            key.starts_with(prefix) && start_after.is_none_or(|after| key.as_str() > after)
        };
        Ok(self
            .state()
            .objects
            .keys()
            .filter(is_visible)
            .cloned()
            .collect())
    }

    fn delete(&self, key: &str) -> Result<bool, ObjectStoreError> {
        let fault = self
            .io_fault("object.delete")
            .map_err(ObjectStoreError::Io)?;
        let mut state = self.state();
        state.writes += 1;
        let Some(bytes) = state.objects.get(key).cloned() else {
            return Ok(false);
        };
        if fault == Fault::DelayedDelete {
            state.deleted.insert(key.to_owned(), bytes);
            state.pending_deletes.push_back(key.to_owned());
            return Ok(true);
        }
        state.objects.remove(key);
        state.deleted.insert(key.to_owned(), bytes);
        if matches!(fault, Fault::Crash | Fault::CrashEmpty | Fault::CrashWhole) {
            state.down = true;
            return Err(ObjectStoreError::Io(io::Error::other("simulated SIGKILL")));
        }
        if fault == Fault::Fsync {
            return Err(ObjectStoreError::Io(io::Error::other(
                "simulated delete fsync failure",
            )));
        }
        Ok(true)
    }

    fn delete_prefix(&self, prefix: &str) -> Result<u32, ObjectStoreError> {
        if self.is_down() {
            return Err(ObjectStoreError::Io(io::Error::other("simulated SIGKILL")));
        }
        let mut state = self.state();
        let keys: Vec<_> = state
            .objects
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect();
        for key in &keys {
            state.objects.remove(key);
        }
        Ok(keys.len() as u32)
    }
}

pub fn key_set(world: &FaultWorld) -> BTreeSet<String> {
    world.state().objects.keys().cloned().collect()
}
