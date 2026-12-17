use klang_dsp::{AudioBuffer, AudioEffect as _, ExternalPluginBridge};

use super::*;

const WORKER_ENV_MODE: &str = "KLANG_TEST_DSP_WORKER_MODE";

#[derive(Debug)]
struct TestWorkerHost {
    mode: String,
}

#[derive(Debug)]
struct TestWorkerProc {
    mode: String,
    gain: f32,
    blocks: usize,
}

impl ExternalAudioProcessor for TestWorkerProc {
    fn prepare(&mut self, _sample_rate_hz: f32, _max_block_size: usize) {}

    fn reset(&mut self) {
        self.blocks = 0;
    }

    fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) -> bool {
        self.blocks += 1;
        match self.mode.as_str() {
            "crash_second" if self.blocks >= 2 => {
                std::process::abort();
            }
            "hang" => {
                std::thread::sleep(Duration::from_secs(5));
                true
            }
            _ => {
                for s in &mut *left {
                    *s *= self.gain;
                }
                for s in &mut *right {
                    *s *= self.gain;
                }
                true
            }
        }
    }

    fn set_parameter(&mut self, id: &str, value: f32) -> bool {
        if id == "gain" {
            self.gain = value;
            return true;
        }
        false
    }

    fn latency_samples(&self) -> usize {
        64
    }
}

fn test_param_descriptor(id: String, name: String) -> ExternalParamDescriptor {
    ExternalParamDescriptor {
        id,
        name,
        min: 0.0,
        max: 2.0,
        default: 0.5,
        current: 0.5,
        is_toggle: false,
        is_stepped: false,
        unit: None,
    }
}

impl ExternalPluginHost for TestWorkerHost {
    fn discover(&self) -> Vec<ExternalPluginDescriptor> {
        Vec::new()
    }

    fn inspect_params(
        &self,
        _format: ExternalPluginFormat,
        _plugin_id: &str,
    ) -> Result<Vec<ExternalParamDescriptor>, ExternalPluginError> {
        match self.mode.as_str() {
            "crash_inspect" => std::process::abort(),
            "oversized_inspect" => Ok(vec![test_param_descriptor(
                "x".repeat(MAX_INSPECT_PARAM_ID_BYTES + 1),
                "Gain".to_owned(),
            )]),
            "many_inspect" => Ok((0..=MAX_INSPECT_PARAMS)
                .map(|idx| test_param_descriptor(format!("p{idx}"), format!("P{idx}")))
                .collect()),
            "huge_inspect" => Ok((0..600)
                .map(|idx| test_param_descriptor(format!("p{idx}"), "x".repeat(1024)))
                .collect()),
            _ => Ok(vec![ExternalParamDescriptor {
                id: "gain".to_owned(),
                name: "Gain".to_owned(),
                min: 0.0,
                max: 2.0,
                default: 0.5,
                current: 0.5,
                is_toggle: false,
                is_stepped: false,
                unit: Some("x".to_owned()),
            }]),
        }
    }

    fn instantiate(
        &self,
        state: &ExternalPluginState,
        _sample_rate_hz: f32,
        _max_block_size: usize,
    ) -> Result<Box<dyn ExternalAudioProcessor>, ExternalPluginError> {
        let gain = state.parameters.get("gain").copied().unwrap_or(0.5);
        Ok(Box::new(TestWorkerProc {
            mode: self.mode.clone(),
            gain,
            blocks: 0,
        }))
    }
}

/// Helper test entry point invoked by the parent tests as a child worker process.
#[test]
fn isolated_worker_test_helper() {
    let Ok(mode) = std::env::var(WORKER_ENV_MODE) else {
        return;
    };
    let Some(sock_arg) = std::env::args().next_back() else {
        return;
    };
    let host = TestWorkerHost { mode };
    drop(run_dsp_worker_with_host(Path::new(&sock_arg), &host));
}

fn make_test_host(mode: &str) -> IsolatedPluginHost {
    let exe = std::env::current_exe().unwrap();
    IsolatedPluginHost::new(
        exe,
        vec![
            "--exact".to_owned(),
            "isolated::tests::isolated_worker_test_helper".to_owned(),
            "--".to_owned(),
        ],
    )
    .with_env(WORKER_ENV_MODE, mode)
    // Generous: a loaded CI machine can stall a cross-process round trip well past 100 ms.
    // The hang test overrides this with a short timeout (its worker sleeps for 5 s).
    .with_process_timeout(Duration::from_secs(2))
    .with_control_timeout(Duration::from_secs(5))
}

#[test]
fn isolated_host_processes_audio_params_and_inspect_across_processes() {
    let host = make_test_host("gain");
    let params = host
        .inspect_params(ExternalPluginFormat::Lv2, "http://test.example/gain")
        .unwrap();
    assert_eq!(params.len(), 1);
    assert_eq!(params[0].id, "gain");
    assert_eq!(params[0].unit.as_deref(), Some("x"));

    let state = ExternalPluginState {
        plugin_id: "http://test.example/gain".to_owned(),
        format: ExternalPluginFormat::Lv2,
        parameters: BTreeMap::from([("gain".to_owned(), 0.5_f32)]),
        state_blob_b64: None,
    };
    let mut proc = host.instantiate(&state, 48_000.0, 256).unwrap();
    // Worker latency (64) plus the one-block asynchronous IPC pipeline (max_block = 256).
    assert_eq!(proc.latency_samples(), 64 + 256);

    let mut left = [0.0_f32; 16];
    let mut right = [0.0_f32; 16];
    let mut saw_gain = false;
    let gain_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < gain_deadline {
        left.fill(1.0);
        right.fill(-0.5);
        assert!(proc.process_stereo(&mut left, &mut right));
        if left.iter().all(|&s| (s - 0.5).abs() < 1e-6)
            && right.iter().all(|&s| (s + 0.25).abs() < 1e-6)
        {
            saw_gain = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_gain, "pipeline never emitted processed audio");

    assert!(proc.set_parameter("gain", 0.25));
    let mut saw_updated_gain = false;
    let update_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < update_deadline {
        left.fill(1.0);
        right.fill(-0.5);
        assert!(proc.process_stereo(&mut left, &mut right));
        if left.iter().all(|&s| (s - 0.25).abs() < 1e-6)
            && right.iter().all(|&s| (s + 0.125).abs() < 1e-6)
        {
            saw_updated_gain = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_updated_gain, "pipeline never applied updated parameter");
}

#[test]
fn isolated_host_survives_worker_abort_and_bypasses_cleanly() {
    let host = make_test_host("crash_second");
    let state = ExternalPluginState {
        plugin_id: "http://test.example/crashy".to_owned(),
        format: ExternalPluginFormat::Clap,
        parameters: BTreeMap::from([("gain".to_owned(), 0.5_f32)]),
        state_blob_b64: None,
    };
    let proc = host.instantiate(&state, 48_000.0, 128).unwrap();
    let mut bridge = ExternalPluginBridge::new(state, proc);

    // Feed blocks until the second processed block aborts the worker asynchronously. Once the
    // parent observes the fault, dry audio must pass through untouched.
    let mut left = [0.0_f32; 32];
    let mut right = [0.0_f32; 32];
    let mut saw_fault = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        left.fill(0.75);
        right.fill(-0.25);
        let mut buf = AudioBuffer::new(&mut left, &mut right);
        bridge.process(&mut buf);
        if bridge.is_faulted() {
            assert!(left.iter().all(|&s| (s - 0.75).abs() < 1e-6));
            assert!(right.iter().all(|&s| (s + 0.25).abs() < 1e-6));
            saw_fault = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(saw_fault, "worker abort never marked the bridge faulted");

    // Subsequent blocks stay bypassed cleanly.
    left.fill(0.6);
    right.fill(0.6);
    let mut bypassed_buf = AudioBuffer::new(&mut left, &mut right);
    bridge.process(&mut bypassed_buf);
    assert!(left.iter().all(|&s| (s - 0.6).abs() < 1e-6));
}

#[test]
fn worker_socket_dir_must_be_private_and_ours() {
    let tmp = tempfile::tempdir().unwrap();
    let uid = fs::metadata("/proc/self").unwrap().uid();

    let fresh = tmp.path().join("fresh");
    ensure_private_dir(&fresh, uid).unwrap();
    assert_eq!(fs::metadata(&fresh).unwrap().mode() & 0o777, 0o700);
    // An existing private dir of ours is reused.
    ensure_private_dir(&fresh, uid).unwrap();

    let shared = tmp.path().join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
    let err = ensure_private_dir(&shared, uid).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert!(err.to_string().contains("mode 755"), "{err}");

    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&fresh, &link).unwrap();
    assert!(
        ensure_private_dir(&link, uid)
            .unwrap_err()
            .to_string()
            .contains("symlink")
    );

    // Someone else's directory (simulated by expecting a different uid) is refused.
    let foreign = ensure_private_dir(&fresh, uid.wrapping_add(1)).unwrap_err();
    assert!(foreign.to_string().contains("owned by uid"), "{foreign}");
}

#[test]
fn isolated_host_survives_inspect_crash_and_process_hang() {
    let crash_host = make_test_host("crash_inspect");
    let err = crash_host
        .inspect_params(ExternalPluginFormat::Lv2, "http://test.example/crash")
        .unwrap_err();
    assert!(matches!(err, ExternalPluginError::LoadFailed(_)));

    let hang_host = make_test_host("hang").with_process_timeout(Duration::from_millis(60));
    let state = ExternalPluginState {
        plugin_id: "http://test.example/hang".to_owned(),
        format: ExternalPluginFormat::Lv2,
        parameters: BTreeMap::new(),
        state_blob_b64: None,
    };
    let proc = hang_host.instantiate(&state, 48_000.0, 64).unwrap();
    let mut bridge = ExternalPluginBridge::new(state, proc);
    let mut left = [0.5_f32; 16];
    let mut right = [0.5_f32; 16];
    let first_started = Instant::now();
    let mut first_buf = AudioBuffer::new(&mut left, &mut right);
    bridge.process(&mut first_buf);
    assert!(
        first_started.elapsed() < Duration::from_secs(2),
        "RT callback blocked on a hung worker"
    );

    let mut faulted = bridge.is_faulted();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !faulted {
        left.fill(0.5);
        right.fill(0.5);
        let mut buf = AudioBuffer::new(&mut left, &mut right);
        bridge.process(&mut buf);
        faulted = bridge.is_faulted();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        faulted,
        "hung worker timeout never marked the bridge faulted"
    );

    left.fill(0.6);
    right.fill(-0.2);
    let mut dry_buf = AudioBuffer::new(&mut left, &mut right);
    bridge.process(&mut dry_buf);
    assert!(left.iter().all(|&s| (s - 0.6).abs() < 1e-6));
    assert!(right.iter().all(|&s| (s + 0.2).abs() < 1e-6));
}

#[test]
fn rt_process_and_set_parameter_do_not_block_on_hung_worker() {
    let host = make_test_host("hang").with_process_timeout(Duration::from_secs(30));
    let state = ExternalPluginState {
        plugin_id: "http://test.example/hang".to_owned(),
        format: ExternalPluginFormat::Lv2,
        parameters: BTreeMap::new(),
        state_blob_b64: None,
    };
    let mut proc = host.instantiate(&state, 48_000.0, 64).unwrap();
    let mut left = [0.5_f32; 16];
    let mut right = [0.5_f32; 16];
    let rt_started = Instant::now();
    for _ in 0..4 {
        assert!(proc.process_stereo(&mut left, &mut right));
    }
    assert!(proc.set_parameter("gain", 0.25));
    assert!(
        rt_started.elapsed() < Duration::from_secs(5),
        "process_stereo/set_parameter blocked on worker socket I/O"
    );

    let drop_started = Instant::now();
    drop(proc);
    assert!(
        drop_started.elapsed() < Duration::from_secs(5),
        "dropping the processor blocked on a hung worker"
    );
}

#[test]
fn isolated_inspect_rejects_oversized_and_excessive_descriptors() {
    let oversized_host = make_test_host("oversized_inspect");
    let oversized_err = oversized_host
        .inspect_params(ExternalPluginFormat::Lv2, "http://test.example/oversized")
        .unwrap_err();
    assert!(matches!(oversized_err, ExternalPluginError::LoadFailed(_)));

    let many_host = make_test_host("many_inspect");
    let many_err = many_host
        .inspect_params(ExternalPluginFormat::Lv2, "http://test.example/many")
        .unwrap_err();
    assert!(matches!(many_err, ExternalPluginError::LoadFailed(_)));

    let huge_host = make_test_host("huge_inspect");
    let huge_err = huge_host
        .inspect_params(ExternalPluginFormat::Lv2, "http://test.example/huge")
        .unwrap_err();
    assert!(matches!(huge_err, ExternalPluginError::LoadFailed(_)));
}
