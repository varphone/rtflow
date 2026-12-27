use super::runtime::{EdgeRuntime, IngressPort, NodeCounters, NodeRuntime};
use rtflow_runtime::Clock;

use super::*;

pub(super) struct NodeSpec {
    element: Arc<dyn Element>,
    input: QueueConfig,
}
#[derive(Clone, Copy)]
pub(super) struct LinkSpec {
    from: ElementId,
    to: ElementId,
    queue: QueueConfig,
}

pub struct PipelineBuilder {
    nodes: Vec<NodeSpec>,
    links: Vec<LinkSpec>,
    event_sink: Arc<dyn EventSink>,
    shutdown_grace: std::time::Duration,
    clock: Option<Arc<dyn Clock>>,
}
impl Default for PipelineBuilder {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            links: Vec::new(),
            event_sink: Arc::new(NoopEventSink),
            shutdown_grace: std::time::Duration::from_secs(5),
            clock: None,
        }
    }
}
impl PipelineBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_element(
        &mut self,
        element: Arc<dyn Element>,
        input: QueueConfig,
    ) -> Result<ElementId> {
        validate_queue(input)?;
        let id = ElementId(self.nodes.len());
        self.nodes.push(NodeSpec { element, input });
        Ok(id)
    }

    pub fn event_sink(&mut self, event_sink: Arc<dyn EventSink>) -> &mut Self {
        self.event_sink = event_sink;
        self
    }

    pub fn shutdown_grace(&mut self, grace: std::time::Duration) -> Result<&mut Self> {
        if grace == std::time::Duration::ZERO {
            return Err(Error::Limit("pipeline shutdown grace"));
        }
        self.shutdown_grace = grace;
        Ok(self)
    }

    /// Time source for the pipeline supervisor (default: system clock).
    /// Components spawned by the pipeline derive their clock from the
    /// supervisor, so one injected clock governs the whole graph subtree.
    pub fn clock(&mut self, clock: Arc<dyn Clock>) -> &mut Self {
        self.clock = Some(clock);
        self
    }

    /// Connect two elements.
    ///
    /// The queue capacity raises the target ingress queue size (it is never
    /// smaller than the target input capacity); overflow and block timeout are
    /// applied by the upstream element when it delivers.
    pub fn link(
        &mut self,
        from: ElementId,
        to: ElementId,
        queue: QueueConfig,
    ) -> Result<&mut Self> {
        validate_queue(queue)?;
        if from == to || from.0 >= self.nodes.len() || to.0 >= self.nodes.len() {
            return Err(Error::Media("invalid pipeline link endpoints".into()));
        }
        if self
            .links
            .iter()
            .any(|link| link.from == from && link.to == to)
        {
            return Err(Error::Conflict("pipeline link already exists".into()));
        }
        self.links.push(LinkSpec { from, to, queue });
        Ok(self)
    }

    pub async fn build(self) -> Result<Pipeline> {
        if self.nodes.is_empty() {
            return Err(Error::Media("pipeline has no elements".into()));
        }
        validate_acyclic(self.nodes.len(), &self.links)?;

        let transition = StateTransition {
            from: PipelineState::Created,
            to: PipelineState::Ready,
        };
        let mut prepared: Vec<Arc<dyn Element>> = Vec::new();
        for node in &self.nodes {
            if let Err(error) = node.element.change_state(transition).await {
                for element in prepared.into_iter().rev() {
                    if let Err(rollback_error) = element
                        .change_state(StateTransition {
                            from: PipelineState::Ready,
                            to: PipelineState::Stopped,
                        })
                        .await
                    {
                        tracing::error!(error=%rollback_error, "pipeline element rollback failed");
                    }
                }
                return Err(error);
            }
            prepared.push(node.element.clone());
        }

        let supervisor = match &self.clock {
            Some(clock) => TaskSupervisor::new_with_clock(self.event_sink.clone(), clock.clone()),
            None => TaskSupervisor::new(self.event_sink.clone()),
        };
        let cancel = supervisor.cancellation_token();
        let (state_tx, state_rx) = watch::channel(PipelineState::Ready);
        // Ingress capacity per node: its own input queue, raised by any incoming
        // link that asks for more room. Links no longer own a channel and a
        // relay task: the upstream element delivers straight into the target
        // ingress, applying the link overflow policy there.
        let mut capacities = self
            .nodes
            .iter()
            .map(|node| node.input.capacity)
            .collect::<Vec<_>>();
        for link in &self.links {
            if let Some(slot) = capacities.get_mut(link.to.0) {
                *slot = (*slot).max(link.queue.capacity);
            }
        }
        let mut inputs = Vec::with_capacity(self.nodes.len());
        let mut receivers = Vec::with_capacity(self.nodes.len());
        for (node, capacity) in self.nodes.iter().zip(capacities) {
            let (sender, receiver) = mpsc::channel(capacity);
            inputs.push(IngressPort {
                sender,
                queue: node.input,
            });
            receivers.push(Some(receiver));
        }

        let stats = (0..self.nodes.len())
            .map(|_| Arc::new(NodeCounters::default()))
            .collect::<Vec<_>>();
        let mut outgoing_by_node = (0..self.nodes.len())
            .map(|_| Vec::new())
            .collect::<Vec<_>>();
        for link in &self.links {
            if let (Some(outgoing), Some(input)) =
                (outgoing_by_node.get_mut(link.from.0), inputs.get(link.to.0))
            {
                outgoing.push(EdgeRuntime {
                    sender: input.sender.clone(),
                    queue: link.queue,
                    dropped: Arc::new(AtomicU64::new(0)),
                });
            }
        }
        for (index, node) in self.nodes.iter().enumerate() {
            let outgoing = outgoing_by_node
                .get_mut(index)
                .map_or_else(Vec::new, std::mem::take);
            let runtime = NodeRuntime {
                element: node.element.clone(),
                input: receivers
                    .get_mut(index)
                    .and_then(|receiver| receiver.take())
                    .ok_or_else(|| Error::Media("pipeline input state is inconsistent".into()))?,
                outgoing,
                state: state_rx.clone(),
                cancel: cancel.clone(),
                counters: stats
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| Arc::new(NodeCounters::default())),
                event_sink: self.event_sink.clone(),
            };
            supervisor.spawn(
                TaskSpec::new(
                    format!("pipeline-element-{}-{}", index, node.element.name()),
                    Operation::PipelineProcess,
                ),
                runtime.run(),
            );
        }

        Ok(Pipeline {
            elements: self.nodes.into_iter().map(|node| node.element).collect(),
            inputs,
            state: Mutex::new(PipelineState::Ready),
            transition_lock: tokio::sync::Mutex::new(()),
            state_tx,
            cancel,
            supervisor,
            shutdown_grace: self.shutdown_grace,
            stats,
        })
    }
}

pub(super) fn validate_queue(queue: QueueConfig) -> Result<()> {
    if queue.capacity == 0 {
        Err(Error::Limit("pipeline queue capacity"))
    } else if queue.block_timeout == std::time::Duration::ZERO {
        Err(Error::Limit("pipeline block timeout"))
    } else {
        Ok(())
    }
}

pub(super) fn validate_acyclic(nodes: usize, links: &[LinkSpec]) -> Result<()> {
    let mut outgoing = vec![Vec::new(); nodes];
    let mut indegree = vec![0usize; nodes];
    let mut unique = HashSet::new();
    for link in links {
        if link.from.0 >= nodes || link.to.0 >= nodes {
            return Err(Error::Media("pipeline link endpoint out of range".into()));
        }
        if !unique.insert((link.from, link.to)) {
            return Err(Error::Conflict("pipeline link already exists".into()));
        }
        if let Some(out) = outgoing.get_mut(link.from.0) {
            out.push(link.to.0);
        }
        if let Some(degree) = indegree.get_mut(link.to.0) {
            *degree = degree.saturating_add(1);
        }
    }
    let mut ready = indegree
        .iter()
        .enumerate()
        .filter_map(|(index, degree)| (*degree == 0).then_some(index))
        .collect::<VecDeque<_>>();
    let mut visited: usize = 0;
    while let Some(node) = ready.pop_front() {
        visited = visited.saturating_add(1);
        for &next in outgoing.get(node).into_iter().flatten() {
            if let Some(degree) = indegree.get_mut(next) {
                *degree = degree.saturating_sub(1);
                if *degree == 0 {
                    ready.push_back(next);
                }
            }
        }
    }
    if visited == nodes {
        Ok(())
    } else {
        Err(Error::Conflict("pipeline graph contains a cycle".into()))
    }
}
