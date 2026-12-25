//! Runs the clean-up and meeting models through the app's own code, with timings.
//!
//! usage: cargo run --example llm_probe -- clean   <cpu|gpu|device-id> <cases.jsonl>
//!        cargo run --example llm_probe -- actions <cpu|gpu> <cases.json>
//!
//! FLOWSCRIBE_GGUF, FLOWSCRIBE_V3_GGUF and TAURSCRIBE_ACTIONS_GGUF pick a model file.
//! One JSON line per case: the output, how long it took and memory in use.
use std::sync::atomic::AtomicBool;
use std::time::Instant;
use taurscribe_lib::dictation::llm;
use taurscribe_lib::meetings::action_extraction as actions;

fn memory_mb() -> u64 {
    let pid = sysinfo::get_current_pid().unwrap();
    let mut system = sysinfo::System::new().unwrap();
    let _ = system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).map_or(0, |p| p.memory() / 1_000_000)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [what, device, path] = args.as_slice() else {
        panic!("usage: llm_probe <clean|actions> <cpu|gpu|device-id> <cases>");
    };
    let use_gpu = device != "cpu";
    let cases = std::fs::read_to_string(path).unwrap();
    match what.as_str() {
        "clean" => {
            let id = (!["cpu", "gpu"].contains(&device.as_str())).then_some(device.as_str());
            let started = Instant::now();
            let mut engine = llm::LLMEngine::new_on(use_gpu, id).unwrap();
            println!(
                "{}",
                serde_json::json!({"loaded_ms": started.elapsed().as_millis(), "device": engine.device_key(), "mb": memory_mb()})
            );
            for line in cases.lines().filter(|line| !line.trim().is_empty()) {
                let case: serde_json::Value = serde_json::from_str(line).unwrap();
                let tag = |name: &str, default: &str| case[name].as_str().unwrap_or(default).to_string();
                let request = llm::FlowRequest {
                    engine: tag("engine", "whisper"),
                    level: tag("level", "clean"),
                    app: tag("app", "generic"),
                    vocab: vec![],
                    prev: None,
                };
                let text = case["text"].as_str().unwrap();
                let started = Instant::now();
                let out = engine.clean_transcript(text, &request).map_err(|e| e.to_string());
                println!(
                    "{}",
                    serde_json::json!({"ms": started.elapsed().as_millis(), "level": request.level, "in": text, "out": out, "mb": memory_mb()})
                );
            }
        }
        "actions" => {
            let cases: serde_json::Value = serde_json::from_str(&cases).unwrap();
            for case in cases.as_array().unwrap() {
                let turns: Vec<_> = case["turns"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|turn| actions::SourceTurn {
                        id: turn["id"].as_str().unwrap()[1..].parse().unwrap(),
                        speaker: turn["speaker"].as_str().unwrap().into(),
                        start_ms: 0,
                        text: turn["text"].as_str().unwrap().into(),
                    })
                    .collect();
                let cancel = AtomicBool::new(false);
                let started = Instant::now();
                let date = case["meeting_date"].as_str().unwrap();
                let items = actions::extract(1, date, &turns, Default::default(), use_gpu, &cancel, |_, _| {});
                let actions_ms = started.elapsed().as_millis();
                let title = actions::suggest_title(&turns, use_gpu, &cancel);
                println!(
                    "{}",
                    serde_json::json!({"id": case["id"], "turns": turns.len(), "actions_ms": actions_ms,
                        "title_ms": started.elapsed().as_millis() - actions_ms, "title": title, "items": items, "mb": memory_mb()})
                );
            }
        }
        other => panic!("unknown mode {other}"),
    }
}
