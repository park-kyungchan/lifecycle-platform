//! One `System` shared by the threads of one `ap merge run` pass (`specs/ap/merge.md` R3).
//!
//! The port is one value borrowed mutably, so the threads of a pass (one a trunk) reach it
//! through one mutex: a call holds the mutex for its own length only. A wait (`pause`) does not
//! hold it when the port's clock is the real one, so the wait of one trunk for its check delays
//! no other trunk; a port whose clock is not the real one (a test's) keeps its own `pause`.

use crate::host::{Answer, Examined, Network, System, WayOut};
use serde_json::Value;
use std::{
    ffi::OsString,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime},
};

pub(super) struct Shared<'a, S: System> {
    inner: &'a Mutex<&'a mut S>,
    real_clock: bool,
}

impl<S: System> Clone for Shared<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: System> Copy for Shared<'_, S> {}

/// Whether the port's `now` follows the wall clock, so that `pause` is a plain sleep.
pub(super) fn follows_wall_clock(s: &impl System) -> bool {
    let before = s.now();
    std::thread::sleep(Duration::from_millis(2));
    s.now().saturating_duration_since(before) >= Duration::from_millis(1)
}

impl<'a, S: System> Shared<'a, S> {
    pub(super) fn new(inner: &'a Mutex<&'a mut S>, real_clock: bool) -> Self {
        Self { inner, real_clock }
    }

    fn port(&self) -> MutexGuard<'a, &'a mut S> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<S: System> System for Shared<'_, S> {
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        self.port().call(program, args, input, ms)
    }
    fn call_limit(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        limit: u64,
    ) -> Answer {
        self.port().call_limit(program, args, input, ms, limit)
    }
    fn call_env(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        env: &[(&str, &str)],
    ) -> Answer {
        self.port().call_env(program, args, input, ms, env)
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.port().read(path)
    }
    fn workspace_root(&self) -> PathBuf {
        self.port().workspace_root()
    }
    fn work_root(&self) -> PathBuf {
        self.port().work_root()
    }
    fn platforms_root(&self) -> PathBuf {
        self.port().platforms_root()
    }
    fn external_root(&self) -> PathBuf {
        self.port().external_root()
    }
    fn home(&self) -> Option<PathBuf> {
        self.port().home()
    }
    fn cwd(&self) -> std::io::Result<PathBuf> {
        self.port().cwd()
    }
    fn directory(&self, path: &str) -> std::io::Result<PathBuf> {
        self.port().directory(path)
    }
    fn now(&self) -> Instant {
        self.port().now()
    }
    fn wall(&self) -> SystemTime {
        self.port().wall()
    }
    fn pause(&mut self, duration: Duration) {
        if self.real_clock {
            std::thread::sleep(duration);
        } else {
            // A clock the port keeps itself: let the other threads' calls in between.
            std::thread::sleep(Duration::from_millis(1));
            self.port().pause(duration);
        }
    }
    fn launch(
        &mut self,
        argv: &[String],
        env: &[(String, String)],
        cwd: &str,
        files: [std::fs::File; 3],
    ) -> std::io::Result<std::process::Child> {
        self.port().launch(argv, env, cwd, files)
    }
    fn launched_finished(&self, pid: u32) {
        self.port().launched_finished(pid);
    }
    fn units(&self) -> bool {
        self.port().units()
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.port().policy_file()
    }
    fn git_hooks(&self) -> Option<PathBuf> {
        self.port().git_hooks()
    }
    fn examine_key(&self, path: &str) -> std::io::Result<Examined> {
        self.port().examine_key(path)
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.port().environment()
    }
    fn network(&mut self) -> std::io::Result<Network> {
        self.port().network()
    }
    fn way_out(&self) -> Arc<dyn WayOut> {
        self.port().way_out()
    }
    fn store_url_env(&self) -> Option<OsString> {
        self.port().store_url_env()
    }
    fn client_policy_file(&self) -> Option<PathBuf> {
        self.port().client_policy_file()
    }
}
