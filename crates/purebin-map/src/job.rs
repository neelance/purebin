//! A tool and its runs as nodes: [`Tool`] (a template, the harness's setup
//! for its processes, the points where each run mounts its inputs, its
//! pooled workers) and jobs (one run of a tool with given arguments and
//! inputs: the cache asked, the tool run or waited for, its exit status and
//! output tree, for its inputs as they are).

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::kernel::{EXIT_ABORTED, Ended, Kernel, Node, Program, Step, Template};
use purebin_host::cache::{Answer, Cache, Key};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Mounted, Ram, Reads, Tree, Var};

/// A variable that stands for another, switched per run: a pooled image
/// mounts these, and each run points them at its job's inputs.
pub(crate) struct Slot(Cell<&'static dyn Var>);

impl Slot {
    fn new(var: &'static dyn Var) -> &'static Slot {
        Box::leak(Box::new(Slot(Cell::new(var))))
    }
}

impl Node for Slot {
    fn current(&self) -> bool {
        self.0.get().current()
    }
}

impl Var for Slot {
    fn tree(&self) -> Tree {
        self.0.get().tree()
    }
    fn kind(&self) -> purebin_posix::fs::Kind {
        self.0.get().kind()
    }
}

/// Nothing: what a slot holds before its first run.
struct Nothing;

impl Node for Nothing {
    fn current(&self) -> bool {
        true
    }
}

impl Var for Nothing {
    fn tree(&self) -> Tree {
        Tree::empty()
    }
}

/// A mount point of the tool's runs, and what checks a recorded run's
/// reads there (through a slot pointed at the asking job's input).
struct Point {
    at: &'static str,
    slot: &'static Slot,
    check: &'static Reads,
}

/// A tool run per job (see the [crate docs](crate)): a template and the
/// harness's setup for each of its processes, the points where every run
/// mounts its inputs (`/` first), its workers (one per image of the
/// template), and how its runs went. Lives for the rest of the run.
pub struct Tool {
    pub(crate) name: &'static str,
    cache: &'static Cache,
    template: Cell<Option<&'static Template>>,
    setup: RefCell<Option<Box<dyn Fn(&'static Program, &'static Fds, &'static Files)>>>,
    points: RefCell<Vec<Point>>,
    workers: RefCell<Vec<&'static Worker>>,
    ran: Cell<u32>,
    hits: Cell<u32>,
}

impl Tool {
    /// A tool named `name` (its runs' cache records are under that name):
    /// `elf` (a template named after it), each run a process of its own
    /// with its inputs at `mounts` (absolute, `/` first: one input per
    /// point, [`Graph::run`](crate::Graph::run)), its output at `/out`;
    /// `setup` gives each its syscall table.
    pub fn new(k: &mut Kernel, cache: &'static Cache, name: &'static str, elf: &'static [u8], mounts: &[&'static str], setup: impl Fn(&'static Program, &'static Fds, &'static Files) + 'static) -> &'static Tool {
        assert!(mounts.first() == Some(&"/"), "tool {name}: its first mount point is /");
        let tool = Tool::bare(cache, name);
        for at in mounts {
            tool.add_point(at);
        }
        tool.set(k.template(name, elf), Box::new(setup));
        tool
    }

    /// A tool without its binary yet ([`set`](Self::set)) or mount points.
    pub(crate) fn bare(cache: &'static Cache, name: &'static str) -> &'static Tool {
        let tool: &'static Tool = Box::leak(Box::new(Tool {
            name,
            cache,
            template: Cell::new(None),
            setup: RefCell::new(None),
            points: RefCell::default(),
            workers: RefCell::default(),
            ran: Cell::new(0),
            hits: Cell::new(0),
        }));
        purebin::kernel::register_subsystem(tool);
        tool
    }

    /// Its template and the setup of each of its processes.
    pub(crate) fn set(&self, template: &'static Template, setup: Box<dyn Fn(&'static Program, &'static Fds, &'static Files)>) {
        assert!(self.template.get().is_none(), "tool {}: one binary", self.name);
        self.template.set(Some(template));
        *self.setup.borrow_mut() = Some(setup);
    }

    /// Every run mounts an input at `at`.
    pub(crate) fn add_point(&self, at: &'static str) {
        assert!(self.workers.borrow().is_empty(), "tool {}: mount points come before its first run", self.name);
        let slot = Slot::new(&Nothing);
        let latest = Mounted::Var(slot).latest();
        let check = Reads::new(latest, latest, Some(slot), at.trim_start_matches('/').as_bytes());
        self.points.borrow_mut().push(Point { at, slot, check });
    }

    /// How often it ran (cache misses).
    pub fn runs(&self) -> u32 {
        self.ran.get()
    }

    /// How often the action cache answered for a job (also one whose
    /// reads still held when an input changed).
    pub fn hits(&self) -> u32 {
        self.hits.get()
    }

    /// A job running this tool with `argv` (argv[0] included) on `inputs`
    /// (one per mount point). Owned by whoever asked for it.
    pub(crate) fn job(&'static self, argv: Vec<String>, inputs: Vec<In>) -> Box<Job> {
        assert!(inputs.len() == self.points.borrow().len(), "tool {}: {} inputs for {} mount points", self.name, inputs.len(), self.points.borrow().len());
        let env = self.template.get().map_or(&[][..], |t| t.environment());
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let key = self.cache.key(&format!("map\0{}", self.name), &refs, env);
        Box::new(Job { tool: self, argv, inputs, key, state: RefCell::new(State::Asking), seen: RefCell::new(None) })
    }

    /// A worker for a run: a process of the tool with `argv`, `inputs` at
    /// the mount points (the trees they hold now), its output at `/out`.
    fn spawn(&'static self, argv: &[String], inputs: &[&'static dyn Var], label: String, key: Key) -> &'static Worker {
        let template = self.template.get().unwrap_or_else(|| panic!("map {}: no tool (Map::tool)", self.name));
        let set_up = |p: &'static Program| {
            let fds = Fds::new(p);
            let points = self.points.borrow();
            let slots: Vec<&'static Slot> = inputs.iter().map(|v| Slot::new(*v)).collect();
            // The run's own trees of its inputs (bound at each start):
            // they can't change under it.
            let files = Files::new(fds, slots[0] as &'static dyn Var);
            let out = Ram::new();
            files.mount("/out", out);
            for (point, slot) in points.iter().zip(&slots).skip(1) {
                files.mount(point.at, *slot as &'static dyn Var);
            }
            let reads = files.inputs(); // one set per mount point, in order
            (self.setup.borrow().as_ref().expect("map: the tool's setup"))(p, fds, files);
            assert!(files.inputs().len() == reads.len(), "map {}: the tool's setup mounted an input: give it to its runs (its reads must be in their keys)", self.name);
            let done = RefCell::new(None);
            self.workers.borrow_mut().push(Box::leak(Box::new(Worker { tool: self.name, fds, files, slots, reads, out, run: RefCell::new(None), done })));
        };
        let mut started = None;
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let program = template.spawn(&argv, set_up, |p| {
            let w = *self.workers.borrow().iter().find(|w| w.fds.is_for(p)).expect("map: the image's worker");
            for (slot, var) in w.slots.iter().zip(inputs) {
                slot.0.set(*var);
            }
            w.files.bind_inputs(); // this run's inputs, not the last one's
            w.out.clear(); // what the last run wrote stays with its tree
            *w.done.borrow_mut() = None;
            started = Some(w);
        });
        let w = started.expect("map: the run started");
        *w.run.borrow_mut() = Some((program, label, key));
        w
    }
}

impl purebin::kernel::Subsystem for Tool {
    /// A worker's program exited: its run is stored (`Worker::finish`).
    fn program_exited(&self, program: &'static Program) {
        let worker = self.workers.borrow().iter().copied().find(|w| w.run.borrow().as_ref().is_some_and(|(p, ..)| core::ptr::eq(*p, program)));
        if let Some(w) = worker {
            w.finish(program);
        }
    }
}

/// A process running the tool for one run, as a node: it holds the run's
/// claim in the cache, and is current once the run is stored (its process
/// released). One per image of the tool (a process's descriptors, files,
/// slots and output, made once and reused: `Template::spawn`), for each
/// run of a process with that image.
struct Worker {
    tool: &'static str,
    /// Its image's descriptor table (whose process it runs).
    fds: &'static Fds,
    files: &'static Files,
    /// What its mount points show: pointed at each run's inputs.
    slots: Vec<&'static Slot>,
    /// Its image's reads, one set per mount point.
    reads: Vec<&'static Reads>,
    /// The tree behind its `/out`, emptied at each start.
    out: &'static Ram,
    /// This run's process, arguments and key (none between runs).
    run: RefCell<Option<(&'static Program, String, Key)>>,
    /// Once it's stored: the run's exit status (an abort's:
    /// [`EXIT_ABORTED`]) and output.
    done: RefCell<Option<(u32, Tree)>>,
}

impl Worker {
    /// Its run's `program` exited: the run is stored (any exit is a
    /// result, an abort isn't: `Key::store`), which ends its claim; the
    /// process is released once the kernel is idle. On the exit itself,
    /// whether or not anything still needs the run (a job no evaluation
    /// asks for any more).
    fn finish(&self, program: &'static Program) {
        let Some((_, label, key)) = self.run.borrow_mut().take() else { return };
        let ended = program.ended().expect("an exited run");
        if let Err(e) = key.store(ended, self.out, &self.reads, b"") {
            purebin::klog!("map {}: storing `{label}` in the cache failed: errno {}", self.tool, e.0);
        }
        let done = match ended {
            // Its bytes shared: the tree keeps them when the image's next
            // run empties its output.
            Ended::Exited(status) => (status, Tree::from_fs(self.out)),
            Ended::Aborted(why) => {
                purebin::klog!("map {}: `{label}` aborted: {why}", self.tool);
                (EXIT_ABORTED, Tree::empty())
            }
        };
        program.release_when_idle();
        *self.done.borrow_mut() = Some(done);
    }
}

/// Current once its run is stored (it ends on its program's exit, not
/// through the graph: [`Worker::finish`]).
impl Node for Worker {
    fn current(&self) -> bool {
        self.done.borrow().is_some()
    }
}

/// An input of a job (at one of its tool's mount points): a variable, or
/// another job's output ([`JobRef`]).
#[derive(Clone, Copy)]
pub enum In {
    Var(&'static dyn Var),
    Job(JobRef),
}

impl In {
    fn var(self) -> &'static dyn Var {
        match self {
            In::Var(v) => v,
            In::Job(j) => j.0,
        }
    }

    /// What it is (its identity, for reusing a job asked for again).
    pub(crate) fn id(self) -> usize {
        match self {
            In::Var(v) => v as *const dyn Var as *const () as usize,
            In::Job(j) => j.0 as *const Job as usize,
        }
    }
}

impl From<&'static dyn Var> for In {
    fn from(v: &'static dyn Var) -> In {
        In::Var(v)
    }
}

impl From<JobRef> for In {
    fn from(j: JobRef) -> In {
        In::Job(j)
    }
}

/// A job a mapping asked for ([`Graph::run`](crate::Graph::run)): an
/// input of another, or merged into the map's result.
#[derive(Clone, Copy)]
pub struct JobRef(pub(crate) &'static Job);

enum State {
    /// To ask the cache about: a hit, a wait, or a run.
    Asking,
    /// A run with its key is in flight (a worker, for these inputs or
    /// earlier ones, or another asker's): ask again once it's current.
    Waiting(&'static dyn Node),
    /// A worker runs it.
    Running(&'static Worker),
    /// Its exit status (an abort's: [`EXIT_ABORTED`]) and output.
    Ended(u32, Tree),
    /// Not run: a job it takes its input from failed (why).
    Skipped(String),
}

/// What became of a job (once it's current).
pub(crate) enum Outcome {
    Ran(u32, Tree),
    Skipped(String),
}

/// One run of a tool with given arguments and inputs, as a node: current
/// once it has its exit status and output for its inputs as they are.
/// When they change, it asks the cache again (a hit if what it read still
/// holds), and the tool runs only on a miss. If an input is a job that
/// failed, it doesn't run.
pub(crate) struct Job {
    tool: &'static Tool,
    pub(crate) argv: Vec<String>,
    pub(crate) inputs: Vec<In>,
    /// What it's looked up and stored under in the cache.
    key: Key,
    state: RefCell<State>,
    /// The inputs' hashes its state is for.
    seen: RefCell<Option<Vec<[u8; 32]>>>,
}

impl Job {
    /// What became of it, once it's current.
    pub(crate) fn outcome(&self) -> Option<Outcome> {
        if !self.current() {
            return None;
        }
        match &*self.state.borrow() {
            State::Ended(status, out) => Some(Outcome::Ran(*status, out.clone())),
            State::Skipped(why) => Some(Outcome::Skipped(why.clone())),
            _ => None,
        }
    }

    pub(crate) fn label(&self) -> String {
        self.argv.join(" ")
    }

    /// Its inputs' trees' hashes now.
    fn hashes(&self) -> Vec<[u8; 32]> {
        self.inputs.iter().map(|i| i.var().tree().hash()).collect()
    }

    /// Why it can't run: an input job that failed.
    fn failed_input(&self) -> Option<String> {
        self.inputs.iter().find_map(|i| match i {
            In::Job(j) => match j.0.outcome()? {
                Outcome::Ran(0, _) => None,
                Outcome::Ran(status, _) => Some(format!("`{}` failed (exit {status})", j.0.label())),
                Outcome::Skipped(why) => Some(why),
            },
            In::Var(_) => None,
        })
    }

    /// Asks the cache: its result, a run in flight to wait for, or a
    /// worker started.
    fn ask(&self) {
        if let Some(why) = self.failed_input() {
            *self.state.borrow_mut() = State::Skipped(why);
            return;
        }
        let label = self.label();
        let inputs: Vec<&'static dyn Var> = self.inputs.iter().map(|i| i.var()).collect();
        // The checks look at this job's inputs.
        let points = self.tool.points.borrow();
        for (point, var) in points.iter().zip(&inputs) {
            point.slot.0.set(*var);
        }
        let checks: Vec<&Reads> = points.iter().map(|p| p.check).collect();
        drop(points);
        let mut started = None;
        let answer = self.key.decide(&checks, || {
            purebin::klog!("map {}: running `{label}`", self.tool.name);
            let w = self.tool.spawn(&self.argv, &inputs, label.clone(), self.key.clone());
            started = Some(w);
            w
        });
        *self.state.borrow_mut() = match answer {
            Answer::Hit(record, tree) => {
                self.tool.hits.set(self.tool.hits.get() + 1);
                State::Ended(record.status, tree)
            }
            Answer::Wait(run) => {
                purebin::klog!("map {}: `{label}` is in flight: waiting for it", self.tool.name);
                State::Waiting(run)
            }
            Answer::Run => {
                self.tool.ran.set(self.tool.ran.get() + 1);
                State::Running(started.expect("map: the run started"))
            }
        };
    }
}

impl Node for Job {
    fn current(&self) -> bool {
        matches!(*self.state.borrow(), State::Ended(..) | State::Skipped(_)) && self.seen.borrow().as_ref() == Some(&self.hashes())
    }

    /// Its inputs (variables, other jobs), and the run it waits for.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for i in &self.inputs {
            match *i {
                In::Var(v) => each(v),
                In::Job(j) => each(j.0),
            }
        }
        match *self.state.borrow() {
            State::Waiting(run) => each(run),
            State::Running(w) => each(w),
            _ => {}
        }
    }

    /// Its inputs changed: ask the cache again. Its worker's run is
    /// stored: its result (for the inputs it ran on: a change since asks
    /// again first). A wait is over: ask again.
    fn advance(&self) -> Step {
        let now = Some(self.hashes());
        if *self.seen.borrow() != now {
            *self.seen.borrow_mut() = now;
            self.ask();
            return Step::Moved;
        }
        let state = match &*self.state.borrow() {
            State::Running(w) if w.current() => Some(w.done.borrow().clone().expect("map: a stored run")),
            State::Waiting(run) if run.current() => None,
            State::Asking => None,
            _ => return Step::Waits,
        };
        match state {
            Some((status, out)) => *self.state.borrow_mut() = State::Ended(status, out),
            None => self.ask(),
        }
        Step::Moved
    }
}

/// Its output tree (empty unless it ran: an input of another job).
impl Var for Job {
    fn tree(&self) -> Tree {
        match &*self.state.borrow() {
            State::Ended(_, out) => out.clone(),
            _ => Tree::empty(),
        }
    }
}
