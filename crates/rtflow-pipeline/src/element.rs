use super::*;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ElementId(pub(super) usize);
impl ElementId {
    pub fn index(self) -> usize {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PipelineState {
    Created,
    Ready,
    Playing,
    Paused,
    Stopped,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StateTransition {
    pub from: PipelineState,
    pub to: PipelineState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum OverflowPolicy {
    /// Preserve every frame and propagate backpressure to the upstream element.
    Block,
    /// Preserve real-time latency by dropping a new frame when the queue is full.
    DropNewest,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct QueueConfig {
    pub capacity: usize,
    pub overflow: OverflowPolicy,
    /// Maximum time an upstream element may wait for a full blocking queue.
    pub block_timeout: std::time::Duration,
}
impl Default for QueueConfig {
    fn default() -> Self {
        Self {
            capacity: 32,
            overflow: OverflowPolicy::DropNewest,
            block_timeout: std::time::Duration::from_millis(100),
        }
    }
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ElementOutput {
    Drop,
    One(AccessUnit),
    Many(Vec<AccessUnit>),
}
impl ElementOutput {
    /// Iterate the output without allocating for the common `One` case (the
    /// previous `into_units` built a one-element `Vec` per frame per element).
    pub(super) fn into_units(self) -> Units {
        match self {
            Self::Drop => Units::Empty,
            Self::One(unit) => Units::One(Some(unit)),
            Self::Many(units) => Units::Many(units.into_iter()),
        }
    }
}

pub(super) enum Units {
    Empty,
    One(Option<AccessUnit>),
    Many(std::vec::IntoIter<AccessUnit>),
}

impl Iterator for Units {
    type Item = AccessUnit;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Empty => None,
            Self::One(unit) => unit.take(),
            Self::Many(units) => units.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = match self {
            Self::Empty => 0,
            Self::One(unit) => usize::from(unit.is_some()),
            Self::Many(units) => units.len(),
        };
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for Units {}

/// A pipeline node. Implementations must keep `process` non-blocking; hardware,
/// disk, or CPU-heavy work should be delegated to a dedicated worker.
pub trait Element: Send + Sync {
    fn name(&self) -> &str;

    fn change_state<'a>(&'a self, _transition: StateTransition) -> BoxFuture<'a, Result<()>> {
        Box::pin(ready(Ok(())))
    }

    fn process<'a>(&'a self, input: AccessUnit) -> BoxFuture<'a, Result<ElementOutput>>;
}

#[derive(Default)]
pub struct IdentityElement {
    name: String,
}
impl IdentityElement {
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }
}
impl Element for IdentityElement {
    fn name(&self) -> &str {
        &self.name
    }

    fn process<'a>(&'a self, input: AccessUnit) -> BoxFuture<'a, Result<ElementOutput>> {
        Box::pin(ready(Ok(ElementOutput::One(input))))
    }
}
