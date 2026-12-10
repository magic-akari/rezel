use std::fmt;
use std::sync::Arc;

use crate::{
    Input, IterMode, MountedTree, ParseError, ParseErrorKind, ParseRequest, ParseWrapper, Parser,
    PartialParse, StringInput, SyntaxNode, TextRange, TextSize, Tree, TreeCursor, mounted_prop,
};

const SCAN_WORK_LIMIT: usize = 2_000;

/// Result of an overlay predicate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OverlayMatch {
    /// Exclude this descendant.
    None,
    /// Include the descendant's complete range.
    Node,
    /// Include an explicit absolute input range.
    Range(TextRange),
}

/// Mixed-language overlay selection.
#[derive(Clone)]
pub enum Overlay {
    /// The inner tree replaces the complete host node.
    Replace,
    /// Parse explicit absolute input ranges and mount them as an overlay.
    Ranges(Arc<[TextRange]>),
    /// Collect overlay ranges from descendants of the host node.
    Predicate(Arc<dyn Fn(&SyntaxNode) -> OverlayMatch + Send + Sync>),
}

impl fmt::Debug for Overlay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Replace => formatter.write_str("Replace"),
            Self::Ranges(ranges) => formatter.debug_tuple("Ranges").field(ranges).finish(),
            Self::Predicate(_) => formatter.write_str("Predicate(..)"),
        }
    }
}

/// One nested parser selected by a mixed-parser callback.
#[derive(Clone)]
pub struct NestedParse {
    /// Parser for the inner region.
    pub parser: Arc<dyn Parser>,
    /// Replacement or overlay selection.
    pub overlay: Overlay,
    /// Whether the nested region is surrounded by bracket tokens.
    pub bracketed: bool,
}

impl fmt::Debug for NestedParse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NestedParse")
            .field("parser", &"<parser>")
            .field("overlay", &self.overlay)
            .field("bracketed", &self.bracketed)
            .finish()
    }
}

/// Callback used to select nested parsers from a completed outer tree.
pub type MixedParseSpec = Arc<dyn Fn(&SyntaxNode, &dyn Input) -> Option<NestedParse> + Send + Sync>;

/// Build a mixed-parse wrapper.
#[must_use]
pub fn parse_mixed(spec: MixedParseSpec) -> ParseWrapper {
    Arc::new(move |base, request| {
        Box::new(MixedParse {
            phase: MixedPhase::Outer(base),
            request,
            spec: Arc::clone(&spec),
            stopped_at: None,
        })
    })
}

struct MixedParse {
    phase: MixedPhase,
    request: ParseRequest,
    spec: MixedParseSpec,
    stopped_at: Option<TextSize>,
}

enum MixedPhase {
    Outer(Box<dyn PartialParse>),
    Scan(InnerScan),
    Inner(InnerParses),
    Done,
}

impl MixedParse {
    fn start(&self) -> TextSize {
        self.request
            .selected_ranges()
            .first()
            .map_or(TextSize::from(0), |range| range.start())
    }

    fn end(&self) -> TextSize {
        self.request
            .selected_ranges()
            .last()
            .map_or_else(|| self.request.input().len(), |range| range.end())
    }
}

impl PartialParse for MixedParse {
    fn advance(&mut self) -> Result<Option<Tree>, ParseError> {
        if let MixedPhase::Outer(base) = &mut self.phase {
            let Some(tree) = base.advance()? else {
                return Ok(None);
            };
            self.phase = MixedPhase::Scan(InnerScan::new(tree, self.start()));
        }
        if let MixedPhase::Scan(scan) = &mut self.phase {
            if !scan.advance(&self.request, &self.spec, self.stopped_at)? {
                return Ok(None);
            }
            let tree = scan.cursor.root_tree();
            let jobs = std::mem::take(&mut scan.jobs);
            self.phase = MixedPhase::Inner(InnerParses::new(tree, jobs));
        }
        if let MixedPhase::Inner(inner) = &mut self.phase
            && inner.advance(&self.request, self.stopped_at)?
        {
            let tree = inner.tree.clone();
            self.phase = MixedPhase::Done;
            return Ok(Some(tree));
        }
        Ok(None)
    }

    fn parsed_position(&self) -> TextSize {
        let position = match &self.phase {
            MixedPhase::Outer(_) => self.start(),
            MixedPhase::Scan(scan) => scan.parsed_position(),
            MixedPhase::Inner(inner) => inner.parsed_position(self.end()),
            MixedPhase::Done => self.end(),
        };
        self.stopped_at.map_or(position, |stop| position.min(stop))
    }

    fn stop_at(&mut self, position: TextSize) -> Result<(), ParseError> {
        if position > self.request.input().len() {
            return Err(ParseError::new(
                ParseErrorKind::Input,
                Some(position),
                "mixed parse stop position is outside the input",
            ));
        }
        if self.stopped_at.is_some_and(|previous| position > previous) {
            return Err(ParseError::new(
                ParseErrorKind::Input,
                Some(position),
                "a parse stop position cannot move forward",
            ));
        }
        match &mut self.phase {
            MixedPhase::Outer(base) => base.stop_at(position)?,
            MixedPhase::Inner(inner) => {
                if let Some(active) = &mut inner.active {
                    active.stop_at(position)?;
                }
            }
            MixedPhase::Scan(_) | MixedPhase::Done => {}
        }
        self.stopped_at = Some(position);
        Ok(())
    }

    fn stopped_at(&self) -> Option<TextSize> {
        self.stopped_at
    }
}

struct InnerParseJob {
    parser: Arc<dyn Parser>,
    ranges: Vec<TextRange>,
    overlay: Option<Arc<[TextRange]>>,
    bracketed: bool,
    target: Tree,
    target_start: TextSize,
}

impl InnerParseJob {
    fn start(&self) -> TextSize {
        self.ranges
            .first()
            .map_or(self.target_start, |range| range.start())
    }

    fn start_parse(
        mut self,
        request: &ParseRequest,
        stopped_at: Option<TextSize>,
    ) -> Result<ActiveInnerParse, ParseError> {
        let start = self.start();
        let end = self.ranges.last().map_or(start, |range| range.end());
        let ranges = std::mem::take(&mut self.ranges);
        let request = if ranges.is_empty() {
            ParseRequest::full(Arc::new(StringInput::try_new("")?))
        } else {
            ParseRequest::ranges(Arc::clone(request.input()), ranges)?
        };
        let parse = self.parser.create_parse(request)?;
        let mut active = ActiveInnerParse {
            job: self,
            parse,
            start,
            end,
        };
        if let Some(stop) = stopped_at {
            active.stop_at(stop)?;
        }
        Ok(active)
    }
}

struct ActiveInnerParse {
    job: InnerParseJob,
    parse: Box<dyn PartialParse>,
    start: TextSize,
    end: TextSize,
}

impl ActiveInnerParse {
    fn stop_at(&mut self, position: TextSize) -> Result<(), ParseError> {
        if self.start < self.end && position < self.end {
            self.parse.stop_at(position)?;
        }
        Ok(())
    }

    fn mount(self, tree: Tree) {
        self.job.target.set_prop(
            mounted_prop(),
            MountedTree {
                tree,
                overlay: self.job.overlay,
                parser: self.job.parser,
                bracketed: self.job.bracketed,
            },
        );
    }
}

struct QueuedInnerParse {
    job: InnerParseJob,
    earliest_start: TextSize,
}

struct InnerParses {
    tree: Tree,
    pending: Vec<QueuedInnerParse>,
    active: Option<ActiveInnerParse>,
}

impl InnerParses {
    fn new(tree: Tree, jobs: Vec<Option<InnerParseJob>>) -> Self {
        let mut earliest_start = TextSize::from(u32::MAX);
        // Preserve discovery order even when a later job starts earlier in
        // the input, as with explicitly selected overlay ranges.
        let pending = jobs
            .into_iter()
            .rev()
            .flatten()
            .map(|job| {
                earliest_start = earliest_start.min(job.start());
                QueuedInnerParse {
                    job,
                    earliest_start,
                }
            })
            .collect();
        Self {
            tree,
            pending,
            active: None,
        }
    }

    fn parsed_position(&self, end: TextSize) -> TextSize {
        let pending = self
            .pending
            .last()
            .map_or(end, |queued| queued.earliest_start);
        self.active.as_ref().map_or(pending, |active| {
            pending.min(active.parse.parsed_position().max(active.start))
        })
    }

    fn advance(
        &mut self,
        request: &ParseRequest,
        stopped_at: Option<TextSize>,
    ) -> Result<bool, ParseError> {
        let active = if let Some(active) = self.active.as_mut() {
            active
        } else {
            let Some(queued) = self.pending.pop() else {
                return Ok(true);
            };
            if stopped_at.is_some_and(|stop| queued.job.start() >= stop) {
                return Ok(self.pending.is_empty());
            }
            self.active
                .insert(queued.job.start_parse(request, stopped_at)?)
        };
        let Some(tree) = active.parse.advance()? else {
            return Ok(false);
        };
        self.active
            .take()
            .expect("the inner parse has finished")
            .mount(tree);
        Ok(self.pending.is_empty())
    }
}

struct ActiveOverlay {
    parser: Arc<dyn Parser>,
    predicate: Arc<dyn Fn(&SyntaxNode) -> OverlayMatch + Send + Sync>,
    ranges: Vec<TextRange>,
    bracketed: bool,
    target: Tree,
    start: TextSize,
    insertion_index: usize,
    depth: usize,
}

struct CoveredRanges {
    ranges: Vec<TextRange>,
    job_index: usize,
    depth: usize,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Coverage {
    None,
    Partial,
    Full,
}

struct InnerScan {
    cursor: TreeCursor,
    jobs: Vec<Option<InnerParseJob>>,
    overlays: Vec<ActiveOverlay>,
    covered: Vec<CoveredRanges>,
    earliest_job: Option<TextSize>,
    visit_node: bool,
}

impl InnerScan {
    fn new(tree: Tree, start: TextSize) -> Self {
        Self {
            cursor: TreeCursor::from_tree(
                tree,
                start,
                IterMode::INCLUDE_ANONYMOUS | IterMode::IGNORE_MOUNTS,
            ),
            jobs: Vec::new(),
            overlays: Vec::new(),
            covered: Vec::new(),
            earliest_job: None,
            visit_node: true,
        }
    }

    fn parsed_position(&self) -> TextSize {
        let position = if self.visit_node {
            self.cursor.from()
        } else {
            self.cursor.to()
        };
        self.earliest_job
            .into_iter()
            .chain(self.overlays.first().map(|overlay| overlay.start))
            .fold(position, TextSize::min)
    }

    fn advance(
        &mut self,
        request: &ParseRequest,
        spec: &MixedParseSpec,
        stopped_at: Option<TextSize>,
    ) -> Result<bool, ParseError> {
        for _ in 0..SCAN_WORK_LIMIT {
            if self.visit_node {
                let enter = if stopped_at.is_some_and(|stop| self.cursor.from() >= stop) {
                    false
                } else {
                    self.visit(request, spec)?
                };
                if enter && self.cursor.first_child() {
                    self.enter_scopes();
                    continue;
                }
                self.finish_zero_depth_scopes(request)?;
                self.visit_node = false;
            }

            if self.cursor.next_sibling() {
                self.visit_node = true;
            } else if self.cursor.parent() {
                self.leave_scopes(request)?;
            } else {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn enter_scopes(&mut self) {
        if let Some(active) = self.overlays.last_mut() {
            active.depth += 1;
        }
        if let Some(state) = self.covered.last_mut() {
            state.depth += 1;
        }
    }

    fn leave_scopes(&mut self, request: &ParseRequest) -> Result<(), ParseError> {
        if let Some(active) = self.overlays.last_mut() {
            active.depth -= 1;
        }
        if let Some(state) = self.covered.last_mut() {
            state.depth -= 1;
        }
        self.finish_zero_depth_scopes(request)
    }

    fn finish_zero_depth_scopes(&mut self, request: &ParseRequest) -> Result<(), ParseError> {
        if let Some(active) = self.overlays.pop_if(|active| active.depth == 0)
            && !active.ranges.is_empty()
        {
            validate_inner_ranges(request.input().len(), &active.ranges)?;
            let ranges = intersect_ranges(request.selected_ranges(), &active.ranges);
            if !ranges.is_empty() {
                self.queue(
                    active.insertion_index,
                    InnerParseJob {
                        parser: active.parser,
                        ranges,
                        overlay: Some(relative_ranges(&active.ranges, active.start)),
                        bracketed: active.bracketed,
                        target: active.target,
                        target_start: active.start,
                    },
                );
            }
        }
        self.covered.pop_if(|state| state.depth == 0);
        Ok(())
    }

    fn queue(&mut self, index: usize, job: InnerParseJob) {
        let start = job.start();
        self.earliest_job = Some(
            self.earliest_job
                .map_or(start, |position| position.min(start)),
        );
        if index == self.jobs.len() {
            self.jobs.push(Some(job));
        } else {
            self.jobs[index] = Some(job);
        }
    }

    fn visit(&mut self, request: &ParseRequest, spec: &MixedParseSpec) -> Result<bool, ParseError> {
        let node = self.cursor.node();
        let node_range = node.range();
        let coverage = self
            .covered
            .last()
            .map_or(Coverage::None, |state| cover(&state.ranges, node_range));
        if coverage != Coverage::None {
            return Ok(coverage == Coverage::Partial);
        }
        let nested = if node.node_type().is_anonymous() {
            None
        } else {
            spec(&node, request.input().as_ref())
        };
        let nested = nested
            .filter(|nested| !node_range.is_empty() || matches!(nested.overlay, Overlay::Replace));
        let Some(nested) = nested else {
            if let Some(active) = self.overlays.last_mut() {
                let candidate = match (active.predicate)(&node) {
                    OverlayMatch::None => None,
                    OverlayMatch::Node => Some(node_range),
                    OverlayMatch::Range(range) => Some(range),
                };
                if let Some(candidate) = candidate
                    && !candidate.is_empty()
                {
                    push_range(&mut active.ranges, candidate);
                }
            }
            return Ok(true);
        };
        self.schedule(nested, node_range, request)
    }

    fn schedule(
        &mut self,
        nested: NestedParse,
        node_range: TextRange,
        request: &ParseRequest,
    ) -> Result<bool, ParseError> {
        let was_packed = self.cursor.tree().is_none();
        let target = self.cursor.materialize_current(|old, new| {
            replace_materialized_targets(
                &mut self.jobs,
                &mut self.overlays,
                &self.covered,
                old,
                new,
            );
        });
        if was_packed {
            self.enter_scopes();
        }
        let index = self.jobs.len();
        let start = node_range.start();
        match nested.overlay {
            Overlay::Replace => {
                let ranges = intersect_ranges(request.selected_ranges(), &[node_range]);
                self.queue(
                    index,
                    InnerParseJob {
                        parser: nested.parser,
                        ranges,
                        overlay: None,
                        bracketed: nested.bracketed,
                        target,
                        target_start: start,
                    },
                );
                Ok(false)
            }
            Overlay::Ranges(ranges) => {
                if !ranges.is_empty() {
                    validate_inner_ranges(request.input().len(), &ranges)?;
                    let parse_ranges = intersect_ranges(request.selected_ranges(), &ranges);
                    if !parse_ranges.is_empty() {
                        self.covered.push(CoveredRanges {
                            ranges: parse_ranges.clone(),
                            job_index: index,
                            depth: 0,
                        });
                        self.queue(
                            index,
                            InnerParseJob {
                                parser: nested.parser,
                                ranges: parse_ranges,
                                overlay: Some(relative_ranges(&ranges, start)),
                                bracketed: nested.bracketed,
                                target,
                                target_start: start,
                            },
                        );
                    }
                }
                Ok(true)
            }
            Overlay::Predicate(predicate) => {
                self.jobs.push(None);
                self.overlays.push(ActiveOverlay {
                    parser: nested.parser,
                    predicate,
                    ranges: Vec::new(),
                    bracketed: nested.bracketed,
                    target,
                    start,
                    insertion_index: index,
                    depth: 0,
                });
                Ok(true)
            }
        }
    }
}

fn replace_materialized_targets(
    jobs: &mut [Option<InnerParseJob>],
    overlays: &mut [ActiveOverlay],
    covered: &[CoveredRanges],
    old: &Tree,
    new: &Tree,
) {
    for overlay in overlays {
        if overlay.target.same_identity(old) {
            overlay.target = new.clone();
        }
    }
    for state in covered {
        let Some(job) = jobs[state.job_index].as_mut() else {
            continue;
        };
        if job.target.same_identity(old) {
            job.target = new.clone();
        }
    }
}

fn relative_ranges(ranges: &[TextRange], start: TextSize) -> Arc<[TextRange]> {
    ranges
        .iter()
        .map(|range| TextRange::new(range.start() - start, range.end() - start))
        .collect::<Vec<_>>()
        .into()
}

fn push_range(ranges: &mut Vec<TextRange>, candidate: TextRange) {
    if let Some(previous) = ranges.last_mut()
        && previous.end() == candidate.start()
    {
        *previous = TextRange::new(previous.start(), candidate.end());
    } else {
        ranges.push(candidate);
    }
}

fn cover(ranges: &[TextRange], node: TextRange) -> Coverage {
    for range in ranges {
        if range.start() >= node.end() {
            break;
        }
        if range.end() > node.start() {
            return if range.start() <= node.start() && range.end() >= node.end() {
                Coverage::Full
            } else {
                Coverage::Partial
            };
        }
    }
    Coverage::None
}

fn intersect_ranges(selected: &[TextRange], requested: &[TextRange]) -> Vec<TextRange> {
    let mut intersections = Vec::new();
    let mut selected_index = 0;
    let mut requested_index = 0;
    while selected_index < selected.len() && requested_index < requested.len() {
        let left = selected[selected_index];
        let right = requested[requested_index];
        let start = left.start().max(right.start());
        let end = left.end().min(right.end());
        if start < end {
            intersections.push(TextRange::new(start, end));
        }
        if left.end() <= right.end() {
            selected_index += 1;
        } else {
            requested_index += 1;
        }
    }
    intersections
}

fn validate_inner_ranges(input_length: TextSize, ranges: &[TextRange]) -> Result<(), ParseError> {
    if ranges.is_empty()
        || ranges.iter().any(|range| range.is_empty())
        || ranges.iter().any(|range| range.end() > input_length)
        || ranges
            .windows(2)
            .any(|pair| pair[0].end() > pair[1].start())
    {
        return Err(ParseError::new(
            ParseErrorKind::Input,
            ranges.first().map(|range| range.start()),
            "invalid mixed parse ranges",
        ));
    }
    Ok(())
}
