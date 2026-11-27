use serde_json::json;
use std::{error::Error, io};
use svmscope::{Fixture, Replay};

fn main() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture::from_json(&io::read_to_string(io::stdin())?)?;
    let replay = Replay::from_fixture(&fixture)?;
    let (receipt, profile) = replay.profile(&[])?;
    let trace = replay.trace(&[])?;
    let frames: Vec<_> = profile
        .frames
        .iter()
        .map(|frame| {
            json!({
                "program": frame.program,
                "exclusive_cu": frame.compute_units,
                "instructions": frame.instructions,
                "syscall_estimates": frame.syscall_estimate(),
                "functions": frame.functions,
            })
        })
        .collect();
    let steps: Vec<_> = trace
        .steps
        .iter()
        .map(|step| {
            json!({"program": step.program, "depth": step.depth, "success": step.success,
               "inclusive_cu": step.cu_consumed})
        })
        .collect();
    let output = json!({ "receipt": receipt, "frames": frames, "steps": steps,
                         "failed_step": trace.failed_step });
    serde_json::to_writer(io::stdout(), &output)?;
    Ok(())
}
