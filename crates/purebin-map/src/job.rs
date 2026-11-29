//! A tool and its runs as nodes: [`Tool`] (a template, the harness's setup
//! for its processes, the inputs every run mounts, its pooled workers) and
//! [`Job`] (one run of it with given arguments: the cache asked, the tool
//! run or waited for, its exit status and output tree, for the inputs as
//! they are).

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::kernel::{EXIT_ABORTED, Ended, Node, Program, Step, Template};
use purebin_host::cache::{Answer, Cache, Key};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{FileSystem, Files, Mounted, Ram, Reads, Tree, Var};

/// An input of every run: where it's mounted (`/` for the first).
pub(crate) struct Input {
    pub(crate) at: &'static str,
    pub(crate) var: &'static dyn Var,
    /// What it shows now (for a mapping, and checking recorded reads).
    pub(crate) now: &'static dyn FileSystem,
    /// Checks a run's reads of it.
    check: &'static Reads,
}

/// A tool run per job: its template and the harness's setup for each
/// process, the inputs every run mounts, its workers (one per image of the
/// template), and how its runs went.
pub(crate) struct Tool {
    pub(crate) name: &'static str,
    cache: &'static Cache,
    template: Cell<Option<&'static Template>>,
    setup: RefCell<Option<Box<dyn Fn(&'static Program, &'static Fds, &'static Files)>>>,
    pub(crate) inputs: RefCell<Vec<Input>>,
    workers: RefCell<Vec<&'static Worker>>,
    pub(crate) ran: Cell<u32>,
    pub(crate) hits: Cell<u32>,
}

impl Tool {
    /// A tool named `name` (its runs' cache records are under that name),
    /// without its binary yet ([`set`](Self::set)). Lives for the rest of
    /// the run.
    pub(crate) fn new(cache: &'static Cache, name: &'static str) -> &'static Tool {
        Box::leak(Box::new(Tool {
            name,
            cache,
            template: Cell::new(None),
            setup: RefCell::new(None),
            inputs: RefCell::default(),
            workers: RefCell::default(),
            ran: Cell::new(0),
            hits: Cell::new(0),
        }))
    }

    /// Its template and the setup of each of its processes.
    pub(crate) fn set(&self, template: &'static Template, setup: Box<dyn Fn(&'static Program, &'static Fds, &'static Files)>) {
        assert!(self.template.get().is_none(), "map {}: one tool", self.name);
        self.template.set(Some(template));
        *self.setup.borrow_mut() = Some(setup);
    }

    /// Every run mounts `var` at `at` (`/` first).
    pub(crate) fn add_input(&self, at: &'static str, var: &'static dyn Var) {
        let now = Mounted::Var(var).latest();
        let check = Reads::new(now, now, Some(var), at.trim_start_matches('/').as_bytes());
        self.inputs.borrow_mut().push(Input { at, var, now, check });
    }

    /// The inputs' trees' hashes now.
    pub(crate) fn hashes(&self) -> Vec<[u8; 32]> {
        self.inputs.borrow().iter().map(|i| i.var.tree().hash()).collect()
    }

    /// A job running this tool with `argv` (argv[0] included). Owned by
    /// whoever asked for it.
    pub(crate) fn job(&'static self, argv: Vec<String>) -> Box<Job> {
        let env = self.template.get().map_or(&[][..], |t| t.environment());
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let key = self.cache.key(&format!("map\0{}", self.name), &refs, env);
        Box::new(Job { tool: self, argv, key, state: RefCell::new(State::Asking), seen: RefCell::new(None) })
    }

    /// A worker for a run: a process of the tool with `argv`, the first
    /// input at `/` (the tree it holds now), its output at `/out`, the
    /// other inputs.
    fn spawn(&'static self, argv: &[String], label: String, key: Key) -> &'static Worker {
        let template = self.template.get().unwrap_or_else(|| panic!("map {}: no tool (Map::tool)", self.name));
        let set_up = |p: &'static Program| {
            let fds = Fds::new(p);
            let inputs = self.inputs.borrow();
            // The run's own tree of the input (bound at each start): it
            // can't change under it.
            let files = Files::new(fds, inputs[0].var);
            let out = Ram::new();
            files.mount("/out", out);
            for i in &inputs[1..] {
                files.mount(i.at, i.var);
            }
            let reads = files.inputs(); // the input (its root), then the others
            (self.setup.borrow().as_ref().expect("map: the tool's setup"))(p, fds, files);
            assert!(files.inputs().len() == reads.len(), "map {}: the tool's setup mounted an input: mount it with Map::mount (its reads must be in the runs' keys)", self.name);
            let done = RefCell::new(None);
            self.workers.borrow_mut().push(Box::leak(Box::new(Worker { tool: self.name, fds, reads, out, run: RefCell::new(None), done })));
        };
        let mut started = None;
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let program = template.spawn(&argv, set_up, |p| {
            let w = *self.workers.borrow().iter().find(|w| w.fds.is_for(p)).expect("map: the image's worker");
            w.out.clear(); // what the last run wrote stays with its tree
            *w.done.borrow_mut() = None;
            started = Some(w);
        });
        let w = started.expect("map: the run started");
        *w.run.borrow_mut() = Some((program, label, key));
        w
    }

    /// `program` exited: if it's one of its workers' runs, the run is
    /// stored ([`Worker::finish`]).
    pub(crate) fn program_exited(&self, program: &'static Program) {
        let worker = self.workers.borrow().iter().copied().find(|w| w.run.borrow().as_ref().is_some_and(|(p, ..)| core::ptr::eq(*p, program)));
        if let Some(w) = worker {
            w.finish(program);
        }
    }
}

/// A process running the tool for one run, as a node: it holds the run's
/// claim in the cache, and is current once the run is stored (its process
/// released). One per image of the tool (a process's descriptors, files
/// and output, made once and reused: `Template::spawn`), for each run of
/// a process with that image.
struct Worker {
    tool: &'static str,
    /// Its image's descriptor table (whose process it runs).
    fds: &'static Fds,
    /// Its image's reads, one set per input.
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
}

/// One run of a tool with given arguments, as a node: current once it has
/// its exit status and output for its inputs as they are. When they
/// change, it asks the cache again (a hit if what it read still holds),
/// and the tool runs only on a miss.
pub(crate) struct Job {
    tool: &'static Tool,
    pub(crate) argv: Vec<String>,
    /// What it's looked up and stored under in the cache.
    key: Key,
    state: RefCell<State>,
    /// The inputs' hashes its state is for.
    seen: RefCell<Option<Vec<[u8; 32]>>>,
}

impl Job {
    /// Its exit status and output, once it's current.
    pub(crate) fn result(&self) -> Option<(u32, Tree)> {
        if !self.current() {
            return None;
        }
        match &*self.state.borrow() {
            State::Ended(status, out) => Some((*status, out.clone())),
            _ => None,
        }
    }

    fn label(&self) -> String {
        self.argv.join(" ")
    }

    /// Asks the cache: its result, a run in flight to wait for, or a
    /// worker started.
    fn ask(&self) {
        let label = self.label();
        let checks: Vec<&Reads> = self.tool.inputs.borrow().iter().map(|i| i.check).collect();
        let mut started = None;
        let answer = self.key.decide(&checks, || {
            purebin::klog!("map {}: running `{label}`", self.tool.name);
            let w = self.tool.spawn(&self.argv, label.clone(), self.key.clone());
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
        matches!(*self.state.borrow(), State::Ended(..)) && self.seen.borrow().as_ref() == Some(&self.tool.hashes())
    }

    /// Its inputs (the tool's), and the run it waits for.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for i in self.tool.inputs.borrow().iter() {
            each(i.var);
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
        let now = Some(self.tool.hashes());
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
