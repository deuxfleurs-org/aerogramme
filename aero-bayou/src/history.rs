use super::*;

pub(crate) struct History<S: BayouState> {
    pub(crate) checkpoint: (Timestamp, S),
    pub(crate) ops: Vec<(Timestamp, S::Op, Option<S>)>,
}

impl<S: BayouState> History<S> {
    pub(crate) fn new() -> Self {
        Self {
            checkpoint: (Timestamp::zero(), S::default()),
            ops: vec![],
        }
    }

    pub(crate) fn current_state(&self) -> &S {
        self.ops
            .last()
            .map(|(_, _, st)| st.as_ref().unwrap())
            .unwrap_or(&self.checkpoint.1)
    }

    pub(crate) fn current_timestamp(&self) -> &Timestamp {
        self.ops
            .last()
            .map(|(ts, _, _)| ts)
            .unwrap_or(&self.checkpoint.0)
    }
}

