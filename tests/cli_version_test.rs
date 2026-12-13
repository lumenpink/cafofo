//! #26: `mocambo --version` / `-V` imprime a versão canônica e sai
//! com código 0 sem subir o servidor.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn run_with_timeout(flag: &str) -> (bool, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_mocambo"))
        .arg(flag)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mocambo");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => {
                let out = child.wait_with_output().expect("wait_with_output");
                return (
                    status.success(),
                    String::from_utf8_lossy(&out.stdout).into_owned(),
                );
            }
            None => {
                if Instant::now() > deadline {
                    let _ = child.kill();
                    panic!("mocambo {flag} não encerrou em 10s (servidor subiu?)");
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[test]
fn test_version_flag_prints_canonical_version_and_exits_zero() {
    let expected = format!("mocambo {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        let (ok, stdout) = run_with_timeout(flag);
        assert!(ok, "mocambo {flag} deve sair com código 0");
        assert_eq!(stdout, expected, "mocambo {flag}");
    }
}
