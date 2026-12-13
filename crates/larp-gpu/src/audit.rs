//! Diagnostics: draws and dispatches that read streamed memory the host has
//! already taken away (`LARP_ARTIFACT_AUDIT=1`, off by default). Nothing here
//! changes what the layer does.
//!
//! The pager's arena (`crate::pager`) hands its pages back to the system
//! (`VirtualFree`, `MEM_DECOMMIT`) once nothing holds them, and may hand the
//! same pages out again at once. A draw recorded before that still reads the
//! range: what the card finds there is zeros or another owner's bytes, which
//! is what stripes and smeared textures in the picture look like.
//!
//! Every stage bind of the layer's own lists (`crate::draw`'s `bind`) tells
//! this module which program it belongs to; every view the stage reads, and
//! every root view, is asked about: whether the range meets the arena
//! (`crate::pager::meets_window`), whether the layer's own buffers on the
//! card hold it (`crate::pieces::holds`), and whether its pages are
//! committed right now (`crate::pager::committed`: one atomic word a page,
//! no lock). A range that is not committed is a miss: counted, named by its
//! program, and said in the journal the first times it happens.
//!
//! The check is made while the lists are recorded, so a range may be given
//! back after it: this is the layer's own reading, not the card's. What it
//! cannot see: a range that was given back and handed out again (it stays
//! committed, and its bytes are another owner's; the CPU-side analogue is
//! `crate::regions::STALE`), and the whole footprint of a texture (a texture
//! view is asked about its first page: its bytes go to the card under a
//! handle, and asking every page of every texture every frame would cost
//! more than the answer is worth).

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// The audit is on (`LARP_ARTIFACT_AUDIT=1`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_ARTIFACT_AUDIT")
            .map(|v| {
                let v = v.trim();
                v == "1" || v.eq_ignore_ascii_case("on")
            })
            .unwrap_or(false);
        if on {
            tracing::info!(
                "artifacts: the residency audit is on: draws that read streamed memory the host gave back are \
                 counted and said (LARP_ARTIFACT_AUDIT)"
            );
        }
        on
    })
}

/// One stage bind being recorded: its program, and whether it read a range
/// that is gone.
#[derive(Default)]
struct Here {
    program: Option<Program>,
    missing: bool,
}

struct Program {
    stage: &'static str,
    hash: String,
    compute: bool,
}

impl Program {
    fn label(&self) -> String {
        let kind = if self.compute { "dispatch" } else { "draw" };
        format!("{kind} {} {}", self.stage, self.hash)
    }
}

thread_local! {
    static HERE: RefCell<Here> = RefCell::new(Here::default());
}

/// Stage binds examined, those that read a range that is gone, views asked,
/// views meeting the arena, misses, the bytes they read, and the texture
/// views among them (no byte count: their bytes go to the card under a
/// handle). Since the last line.
static STAGES: AtomicU64 = AtomicU64::new(0);
static STAGES_MISSING: AtomicU64 = AtomicU64::new(0);
static VIEWS: AtomicU64 = AtomicU64::new(0);
static CANDIDATES: AtomicU64 = AtomicU64::new(0);
static MISSING: AtomicU64 = AtomicU64::new(0);
static MISSING_BYTES: AtomicU64 = AtomicU64::new(0);
static MISSING_TOUCHES: AtomicU64 = AtomicU64::new(0);

/// Views passed in at all, and, of those with no address, by kind: constant,
/// shader, unordered, sampler, console sampler, placed.
static ASKED: AtomicU64 = AtomicU64::new(0);
static NO_RANGE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// The lowest and highest address asked about since the last line (the low
/// one starts above any address so the first ask takes it).
static LOW: AtomicU64 = AtomicU64::new(u64::MAX);
static HIGH: AtomicU64 = AtomicU64::new(0);

/// Since the start, for the mark file: stage binds, misses, bytes.
static EVER: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Misses by program since the last line.
static BY_PROGRAM: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

/// How many misses are said in full, one by one.
const SAID: u64 = 16;
static SAID_COUNT: AtomicU64 = AtomicU64::new(0);

/// What a view's range means: exact bytes, or one address (a texture: its
/// first page stands for its place).
#[derive(Clone, Copy, PartialEq, Eq)]
enum How {
    Bytes,
    Touch,
}

/// A stage bind starts: `name` and `hash` of its program, `compute` for a
/// dispatch. Called by `crate::draw`'s `bind` before the stage's tables are
/// made.
pub(crate) fn stage(name: &'static str, hash: &str, compute: bool) {
    if !on() {
        return;
    }
    ask_stage(name, hash, compute);
}

fn ask_stage(name: &'static str, hash: &str, compute: bool) {
    STAGES.fetch_add(1, Relaxed);
    HERE.with(|here| {
        let mut here = here.borrow_mut();
        here.program = Some(Program {
            stage: name,
            hash: hash.to_owned(),
            compute,
        });
        here.missing = false;
    });
}

/// The stage bind ends: it is counted as one that read a range that is gone
/// if any of its views did.
pub(crate) fn end_stage() {
    if !on() {
        return;
    }
    count_stage();
}

fn count_stage() {
    let (missing, program) = HERE.with(|here| {
        let mut here = here.borrow_mut();
        (std::mem::take(&mut here.missing), here.program.take())
    });
    if !missing {
        return;
    }
    STAGES_MISSING.fetch_add(1, Relaxed);
    if let Some(program) = program {
        let label = program.label();
        let mut by = BY_PROGRAM.lock().unwrap_or_else(|e| e.into_inner());
        match by.iter_mut().find(|e| e.0 == label) {
            Some(entry) => entry.1 += 1,
            None => by.push((label, 1)),
        }
    }
}

/// A view a stage reads (`crate::draw::readable`): asked whether the title
/// memory it names is still committed.
pub(crate) fn view(view: &crate::descriptor::View) {
    if !on() {
        return;
    }
    ASKED.fetch_add(1, Relaxed);
    if let Some(at) = texture(view) {
        check(at, 1, How::Touch);
        return;
    }
    let Some((at, end)) = crate::descriptor::stage::range(view) else {
        // What could not be turned into an address, by kind: the line says
        // so, and that is how a view's bytes stay unasked.
        let slot = match view {
            crate::descriptor::View::Constant(..) => 0,
            crate::descriptor::View::Shader(..) => 1,
            crate::descriptor::View::Unordered(..) => 2,
            crate::descriptor::View::Sampler(_) => 3,
            crate::descriptor::View::ConsoleSampler(_) => 4,
            crate::descriptor::View::Placed(..) => 5,
        };
        NO_RANGE[slot].fetch_add(1, Relaxed);
        return;
    };
    let len = end.saturating_sub(at);
    let how = if len <= 1 { How::Touch } else { How::Bytes };
    check(at as usize, usize::try_from(len).unwrap_or(usize::MAX), how);
}

/// A texture view's title memory: the first address of the object's bytes.
fn texture(view: &crate::descriptor::View) -> Option<usize> {
    use crate::descriptor::View;
    let this = match view {
        View::Shader(this, _) | View::Unordered(this, _, _) => *this as crate::object::This,
        _ => return None,
    };
    let (at, _) = crate::resource::texture_memory(this)?;
    Some(at as usize)
}

/// A root view (`Root::View`): the address the title set, and the size its
/// setter stored with it.
pub(crate) fn root(address: u64, size: u64) {
    if !on() {
        return;
    }
    let len = usize::try_from(size).unwrap_or(0).max(1);
    check(address as usize, len, How::Bytes);
}

/// Asks the pager about `[at, at + len)` and counts a miss.
fn check(at: usize, len: usize, how: How) {
    let len = len.max(1);
    VIEWS.fetch_add(1, Relaxed);
    LOW.fetch_min(at as u64, Relaxed);
    HIGH.fetch_max(at as u64, Relaxed);
    // The layer's own buffers on the card are not the pager's memory.
    if crate::pieces::holds(at as u64, len as u64) {
        return;
    }
    if !crate::pager::meets_window(at as u64, len as u64) {
        return;
    }
    CANDIDATES.fetch_add(1, Relaxed);
    let resident = match how {
        How::Bytes => crate::pager::committed(at, len),
        How::Touch => crate::pager::committed(at, 1),
    };
    if resident {
        return;
    }
    MISSING.fetch_add(1, Relaxed);
    EVER[1].fetch_add(1, Relaxed);
    match how {
        How::Touch => {
            MISSING_TOUCHES.fetch_add(1, Relaxed);
        }
        How::Bytes => {
            MISSING_BYTES.fetch_add(len as u64, Relaxed);
            EVER[2].fetch_add(len as u64, Relaxed);
        }
    }
    HERE.with(|here| here.borrow_mut().missing = true);
    say(at, len, how);
}

/// The first [`SAID`] misses are said in full, with the program that read
/// them.
fn say(at: usize, len: usize, how: How) {
    let nth = SAID_COUNT.fetch_add(1, Relaxed) + 1;
    if nth > SAID {
        return;
    }
    let program = HERE
        .with(|here| here.borrow().program.as_ref().map(Program::label))
        .unwrap_or_else(|| "(no program)".to_owned());
    tracing::warn!(
        program = %program,
        address = format_args!("{at:#x}"),
        len,
        what = match how {
            How::Bytes => "bytes",
            How::Touch => "one address",
        },
        frame = crate::frame::current(),
        nth,
        "artifacts: a draw reads streamed memory the host gave back: its pages are not committed, so the card \
         finds zeros or another owner's bytes there"
    );
}

/// The line, per frame: how many stage binds were asked, how many read a
/// range that is gone, the arena the question is about and the addresses
/// asked, and the programs that missed most. Written into `audit.csv` too
/// when the artifact folder is set.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let stages = STAGES.swap(0, Relaxed);
    let missing_stages = STAGES_MISSING.swap(0, Relaxed);
    let views = VIEWS.swap(0, Relaxed);
    let candidates = CANDIDATES.swap(0, Relaxed);
    let missing = MISSING.swap(0, Relaxed);
    let bytes = MISSING_BYTES.swap(0, Relaxed);
    let touches = MISSING_TOUCHES.swap(0, Relaxed);
    let asked = ASKED.swap(0, Relaxed);
    let no_range: Vec<u64> = NO_RANGE.each_ref().map(|c| c.swap(0, Relaxed)).to_vec();
    let low = LOW.swap(u64::MAX, Relaxed);
    let high = HIGH.swap(0, Relaxed);
    EVER[0].fetch_add(stages, Relaxed);
    if stages == 0 && missing == 0 {
        return;
    }
    let top = {
        let mut by = BY_PROGRAM.lock().unwrap_or_else(|e| e.into_inner());
        by.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let top: Vec<String> = by.iter().take(3).map(|e| format!("{}: {}", e.0, e.1)).collect();
        by.clear();
        top.join("; ")
    };
    let (arena_base, arena_len) = crate::pager::arena();
    let per = |n: u64| n as f64 / frames.max(1.0);
    let kinds = |n: &[u64]| -> String {
        let names = ["constant", "shader", "unordered", "sampler", "console sampler", "placed"];
        let parts: Vec<String> = n
            .iter()
            .enumerate()
            .filter(|(_, v)| **v > 0)
            .map(|(i, v)| format!("{} {}", names[i], v))
            .collect();
        if parts.is_empty() {
            "none".to_owned()
        } else {
            parts.join(", ")
        }
    };
    let low = if low == u64::MAX { 0 } else { low };
    if missing > 0 {
        tracing::info!(
            "artifacts: residency audit, per frame: {:.0} stage binds, {:.0} of them read a range that is gone, \
             {:.0} views asked ({:.0} with an address, {:.0} meeting the arena), {:.0} misses ({} bytes, {:.0} \
             texture touches); arena {:#x}+{:#x}, addresses asked {:#x}..{:#x}; with no address: [{}]; by program \
             [{}]",
            per(stages),
            per(missing_stages),
            per(asked),
            per(views),
            per(candidates),
            per(missing),
            bytes,
            per(touches),
            arena_base,
            arena_len,
            low,
            high,
            kinds(&no_range),
            top,
        );
    } else {
        tracing::info!(
            "artifacts: residency audit, per frame: {:.0} stage binds, {:.0} views asked ({:.0} with an address, \
             {:.0} meeting the arena), no range that is gone; arena {:#x}+{:#x}, addresses asked {:#x}..{:#x}; \
             with no address: [{}]",
            per(stages),
            per(asked),
            per(views),
            per(candidates),
            arena_base,
            arena_len,
            low,
            high,
            kinds(&no_range),
        );
    }
    if crate::artifacts::on() {
        crate::artifacts::audit_row(&format!(
            "{},{},{stages},{missing_stages},{views},{candidates},{missing},{bytes},{touches}",
            crate::artifacts::now_seconds(),
            crate::artifacts::since_start_ms(),
        ));
    }
}

/// Since the start, for the mark file and the report: stage binds, misses,
/// bytes missed.
pub fn summary() -> String {
    if !on() {
        return "off (LARP_ARTIFACT_AUDIT=1 turns it on)".to_owned();
    }
    format!(
        "stage binds {}, misses {}, bytes {}",
        EVER[0].load(Relaxed),
        EVER[1].load(Relaxed),
        EVER[2].load(Relaxed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The commit map's question: every page of the range, not the first one.
    fn all_set(pages: &[AtomicU64], first: usize, last: usize) -> bool {
        (first..=last).all(|p| pages[p / 64].load(Relaxed) & (1u64 << (p % 64)) != 0)
    }

    fn bits(pages: usize, committed: &[usize]) -> Box<[AtomicU64]> {
        let words = pages.div_ceil(64);
        let map: Vec<AtomicU64> = (0..words).map(|_| AtomicU64::new(0)).collect();
        for p in committed {
            map[p / 64].fetch_or(1u64 << (p % 64), Relaxed);
        }
        map.into_boxed_slice()
    }

    #[test]
    fn a_range_is_committed_only_when_every_page_of_it_is() {
        let map = bits(128, &[0, 1, 2, 3]);
        assert!(all_set(&map, 0, 3), "the four committed pages");
        assert!(!all_set(&map, 0, 4), "the fifth page is not committed");
        assert!(!all_set(&map, 4, 4), "a page never committed");
    }

    #[test]
    fn a_page_over_the_last_word_is_not_read_as_committed() {
        let map = bits(70, &[64]);
        assert!(all_set(&map, 64, 64), "the first page of the second word");
        assert!(!all_set(&map, 65, 65), "its neighbour");
        assert!(!all_set(&map, 69, 69), "past the last committed one");
    }

    /// A stage bind that read a gone range is counted once, named by its
    /// program; a clean one is not counted.
    #[test]
    fn a_stage_bind_with_a_gone_range_is_counted_once_by_program() {
        let (stages0, missing0) = (STAGES.load(Relaxed), STAGES_MISSING.load(Relaxed));
        ask_stage("pixel", "deadbeef", false);
        HERE.with(|here| here.borrow_mut().missing = true);
        count_stage();
        ask_stage("vertex", "cafe", false);
        count_stage();
        assert_eq!(STAGES.load(Relaxed) - stages0, 2, "two stage binds asked");
        assert_eq!(
            STAGES_MISSING.load(Relaxed) - missing0,
            1,
            "one of them read a range that is gone"
        );
        let by = BY_PROGRAM.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            by.iter().any(|e| e.0 == "draw pixel deadbeef" && e.1 >= 1),
            "the missing one is named by its program: {by:?}"
        );
    }
}
