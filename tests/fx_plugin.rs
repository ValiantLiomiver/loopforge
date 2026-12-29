use std::{
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{Value, json};

const EXE: &str = env!("CARGO_BIN_EXE_loopforge");

fn send(output: &mut impl Write, bytes: &[u8]) {
    output
        .write_all(&(bytes.len() as u32).to_le_bytes())
        .unwrap();
    output.write_all(bytes).unwrap();
    output.flush().unwrap();
}

fn receive(input: &mut impl Read) -> Vec<u8> {
    let mut size = [0; 4];
    input.read_exact(&mut size).unwrap();
    let mut bytes = vec![0; u32::from_le_bytes(size) as usize];
    input.read_exact(&mut bytes).unwrap();
    bytes
}

#[test]
#[ignore = "compile the CLAP fixture and set LOOPFORGE_TEST_CLAP first"]
fn clap_worker_discovers_restores_parameters_and_processes_stereo() {
    let library =
        std::env::var_os("LOOPFORGE_TEST_CLAP").expect("path to the compiled gain fixture");
    let path = Path::new(&library);
    let mut scanner = Command::new(EXE)
        .args(["--fx-plugin-worker", "CLAP", "scan"])
        .arg(path)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let descriptors: Value =
        serde_json::from_slice(&receive(scanner.stdout.as_mut().unwrap())).unwrap();
    assert!(scanner.wait().unwrap().success());
    let plugin = &descriptors[0];
    assert_eq!(plugin["id"], "org.loopforge.fixture.gain");
    assert_eq!(plugin["parameters"][0]["id"], 4);
    assert_eq!(plugin["state"].as_array().unwrap().len(), 8);

    for (parameters, expected) in [
        (json!([[4, 2.]]), [0.5_f32, -1.]),
        (json!([]), [0.25, -0.5]),
    ] {
        let mut child = Command::new(EXE)
            .args(["--fx-plugin-worker", "CLAP", "process"])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let output = child.stdout.as_mut().unwrap();
        send(&mut input, &serde_json::to_vec(&json!({
            "id": plugin["id"], "rate": 48000, "state": plugin["state"], "parameters": parameters
        })).unwrap());
        assert!(receive(output).is_empty());
        let mut block = Vec::from(0_u64.to_le_bytes());
        block.extend(0_u32.to_le_bytes());
        block.extend(0.25_f32.to_le_bytes());
        block.extend((-0.5_f32).to_le_bytes());
        send(&mut input, &block);
        assert_eq!(
            receive(output),
            expected
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect::<Vec<_>>()
        );
        let mut updated = Vec::from(1_u64.to_le_bytes());
        updated.extend(1_u32.to_le_bytes());
        updated.extend(4_u32.to_le_bytes());
        updated.extend(0.5_f64.to_le_bytes());
        updated.extend_from_slice(&block[12..]);
        send(&mut input, &updated);
        assert_eq!(
            receive(output),
            [0.125_f32, -0.25]
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect::<Vec<_>>()
        );
        drop(input);
        assert!(child.wait().unwrap().success());
    }
    let mut exited = Command::new(EXE)
        .args(["--fx-plugin-worker", "CLAP", "process"])
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = exited.stdin.take().unwrap();
    let mut output = exited.stdout.take().unwrap();
    send(
        &mut input,
        &serde_json::to_vec(&json!({
            "id": plugin["id"], "rate": 48000, "state": plugin["state"], "parameters": [[4, 4.]]
        }))
        .unwrap(),
    );
    assert!(receive(&mut output).is_empty());
    send(&mut input, &[0; 20]);
    assert_eq!(output.read(&mut [0]).unwrap(), 0);
    assert_eq!(exited.wait().unwrap().code(), Some(42));
}
