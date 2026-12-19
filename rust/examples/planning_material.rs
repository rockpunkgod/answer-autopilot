use answer_autopilot::{
    completion::{self, Options},
    materials::material,
    model_prompts::PlanningOrder,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, BufRead},
    time::Duration,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let verified: Value = serde_json::from_slice(&fs::read(
        env::args_os()
            .nth(1)
            .ok_or("missing verified papers resource")?,
    )?)?;
    let order = PlanningOrder::default();
    for line in io::stdin().lock().lines() {
        let req: Value = serde_json::from_str(&line?)?;
        let group = req["grouped"].as_bool().unwrap_or(false);
        let rendered = material(&req["question"], group.then_some(&order), &verified)?;
        let messages = [
            json!({"role":"system","content":answer_autopilot::model_prompts::CLASSIFY}),
            json!({"role":"user","content":rendered}),
        ];
        let opts = Options {
            base: "https://api.deepseek.com",
            model: "deepseek-chat",
            json_mode: true,
            max_tokens: None,
            proxy_port: None,
            timeout: Duration::ZERO,
            attempts: 0,
            purpose: "classify",
            effort: None,
            temperature: None,
        };
        let prepared = completion::prepare(&opts, &messages)?;
        println!(
            "{}",
            json!({"text":rendered,"request_sha":format!("{:x}",Sha256::digest(prepared.body))})
        );
    }
    Ok(())
}
