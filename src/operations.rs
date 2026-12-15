use serde::Serialize;

#[derive(Serialize)]
pub struct Operation {
    pub work_order: String,
    pub operation: &'static str,
    pub sequence: usize,
    pub status: &'static str,
    pub work_center: Option<String>,
    pub blocking: Option<&'static str>,
    pub priority: u64,
    #[serde(skip)]
    pub due: u64,
}

pub(crate) fn dispatch_order(a: &Operation, b: &Operation) -> std::cmp::Ordering {
    (
        a.status == "ready",
        std::cmp::Reverse(a.priority),
        a.due,
        &a.work_order,
        a.sequence,
    )
        .cmp(&(
            b.status == "ready",
            std::cmp::Reverse(b.priority),
            b.due,
            &b.work_order,
            b.sequence,
        ))
}
