//! Protocol 2 JSON stream. Stage numbers always refer to the manifest, even
//! when a model's safe transfer order is different. No USB access here.
use super::*;

pub(crate) fn plan(model: &known::Model, name: &str, data: &[u8], stages: &[proto::PlanStage],
                   from: &str, to: &str, direction: &str, dry_run: bool) -> Value {
    json!({"event":"plan", "model":model.name, "code":model.code, "file":name,
        "sha256":image::hex(&image::sha256(data)), "from":from, "to":to, "direction":direction,
        "unverified":model.level != known::Level::Verified, "dry_run":dry_run,
        "stages":stages.iter().map(|s| json!({"stage":s.stage, "addr":format!("0x{:08x}", s.addr),
            "bytes":s.len, "version":v3(s.ver)})).collect::<Vec<_>>()})
}

pub(crate) fn waiting() -> Value {
    json!({"event":"waiting", "text":"Waiting for the controller to restart"})
}

pub(crate) fn session(n: usize) -> Value { json!({"event":"session", "n":n + 1}) }

pub(crate) fn event(stages: &[proto::PlanStage], event: proto::Event) -> Value {
    let index = |stage| stages.iter().position(|s| s.stage == stage).map(|i| i + 1);
    match event {
        proto::Event::Info(text) => json!({"event":"info", "text":text}),
        proto::Event::Matched(stage) => json!({"event":"matched", "stage":stage,
            "stage_no":index(stage), "stage_count":stages.len()}),
        proto::Event::Block { stage, done, total } => json!({"event":"block", "stage":stage,
            "stage_no":index(stage), "stage_count":stages.len(), "done":done, "total":total}),
    }
}

pub(crate) struct Totals {
    pub(super) data_blocks: usize,
    pub(super) commits_acknowledged: usize,
    sessions: usize,
}

impl Totals {
    pub(crate) fn from_logs(logs: &[Vec<proto::Op>]) -> Self {
        Self {
            sessions: logs.len(),
            data_blocks: logs.iter().flatten().filter(|op| matches!(op, proto::Op::Data { .. })).count(),
            commits_acknowledged: logs.iter().flatten().filter(|op| matches!(op, proto::Op::Commit)).count(),
        }
    }

    pub(crate) fn verify(&self, stages: usize, seen: &str, expected: &str, parts: Vec<Value>, ok: bool, restored: bool) -> Value {
        json!({"event":"verify", "stages":stages, "usb_version":seen, "expected":expected, "parts":parts,
            "ok":ok, "restored":restored, "commits_acknowledged":self.commits_acknowledged})
    }

    // Only after a separate verification and successful journal closure.
    pub(crate) fn success(&self, version: &str) -> Value {
        json!({"ok":true, "sessions":self.sessions, "verified":true, "restored":true,
            "unchanged":self.data_blocks == 0 && self.commits_acknowledged == 0,
            "version":version, "data_blocks":self.data_blocks, "commits_acknowledged":self.commits_acknowledged})
    }
}
