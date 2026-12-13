//! Frame measurement driver for `scripts/bench.sh nsh` (AGENTS.md, "Performance: 120 fps").
//!
//! With `MAILSTREAM_BENCH=scroll` (or `scroll-hover`), waits for the inbox list to populate and
//! settle, then drives a 4000 px triangle-wave scroll across 8 × 3 s legs via
//! `request_animation_frame`, recording every main-thread vsync timestamp and frame work cost to
//! `MAILSTREAM_BENCH_OUT` before exiting cleanly.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use nsh_core::prelude::*;

use crate::store;

const SETTLE: Duration = Duration::from_secs(4);
const LEGS: u32 = 8;
const LEG: Duration = Duration::from_secs(3);
const DISTANCE: f32 = 4000.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    Scroll,
    ScrollHover,
    OpenMail,
}

impl Scenario {
    pub fn name(self) -> &'static str {
        match self {
            Self::Scroll => "scroll",
            Self::ScrollHover => "scroll-hover",
            Self::OpenMail => "open-mail",
        }
    }
}

pub fn scenario() -> Option<Scenario> {
    match std::env::var("MAILSTREAM_BENCH").ok()?.as_str() {
        "scroll" => Some(Scenario::Scroll),
        "scroll-hover" => Some(Scenario::ScrollHover),
        "open-mail" => Some(Scenario::OpenMail),
        _ => None,
    }
}

pub fn requested() -> bool {
    scenario().is_some()
}

/// Attaches the benchmark driver to the virtual conversation list once per process.
pub fn attach_list(
    list_ref: &ElementRef,
    row_ids: impl Fn() -> Vec<String> + 'static,
    open_row: impl Fn(&str) + 'static,
) {
    let Some(scen) = scenario() else {
        return;
    };
    let Some(out) = std::env::var_os("MAILSTREAM_BENCH_OUT").map(PathBuf::from) else {
        return;
    };
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }

    let list_ref = list_ref.clone();
    let row_ids = Rc::new(row_ids);
    let open_row = Rc::new(open_row);
    let launched = Instant::now();

    spawn(async move {
        timer(SETTLE).await;
        // Wait until the list actually has enough rows to exercise the scenario.
        loop {
            if row_ids().len() >= 20 || launched.elapsed() >= Duration::from_secs(20) {
                break;
            }
            timer(Duration::from_millis(200)).await;
        }
        let mut ids = row_ids();
        if scen == Scenario::OpenMail {
            // Also include any bundled rich HTML newsletter thread from the full store list so
            // long multi-tile HTML emails are measured alongside Inbox threads.
            let extra: Vec<String> = store::store().conversations.with_untracked(|list| {
                list.iter()
                    .filter(|c| c.subject.contains("Rust Weekly") && !ids.contains(&c.id))
                    .map(|c| c.id.clone())
                    .collect()
            });
            for id in extra {
                ids.insert(ids.len().min(4), id);
            }
        }
        let started = Instant::now();
        #[cfg(target_os = "macos")]
        nsh_platform_macos::bench_start();

        let step_count = Rc::new(Cell::new(0u64));
        if scen == Scenario::OpenMail {
            drive_open_mail(scen, out, ids, open_row, started, step_count);
        } else {
            drive_frame(scen, out, list_ref, ids, started, step_count);
        }
    });
}

fn drive_frame(
    scen: Scenario,
    out: PathBuf,
    list_ref: ElementRef,
    ids: Vec<String>,
    started: Instant,
    step_count: Rc<Cell<u64>>,
) {
    request_animation_frame(move |_| {
        let elapsed = started.elapsed();
        if elapsed >= LEG * LEGS {
            finish(scen, &out);
            return;
        }
        let leg = elapsed.as_secs_f32() / LEG.as_secs_f32();
        let along = leg.fract();
        let depth = if (leg as u32) % 2 == 0 {
            along
        } else {
            1.0 - along
        };
        list_ref.scroll_to_offset(px(depth * DISTANCE), false);

        let n = step_count.get();
        step_count.set(n + 1);
        if scen == Scenario::ScrollHover && !ids.is_empty() && n % 4 == 0 {
            let idx = ((depth * (ids.len().saturating_sub(1)) as f32) as usize).min(ids.len() - 1);
            store::store().hovered_id.set(Some(ids[idx].clone()));
        }

        drive_frame(scen, out, list_ref, ids, started, step_count);
    });
}

/// Exercises opening conversations from single-column mode, switching between conversations in
/// two-pane split mode, and closing back to single-column while keeping 120Hz ticking continuously.
fn drive_open_mail(
    scen: Scenario,
    out: PathBuf,
    ids: Vec<String>,
    open_row: Rc<dyn Fn(&str)>,
    started: Instant,
    step_idx: Rc<Cell<u64>>,
) {
    // 24 steps × 750ms = 18s (~2160 frames at 120Hz):
    // Repeats: open(single->split), switch, switch, close(split->single) across rich HTML,
    // multi-message, newsletter, and plain-text conversations.
    const STEP_MS: u64 = 750;
    const TOTAL_STEPS: u64 = 24;
    request_animation_frame(move |_| {
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let next_step = step_idx.get();
        if elapsed_ms >= TOTAL_STEPS * STEP_MS {
            finish(scen, &out);
            return;
        }
        if next_step < TOTAL_STEPS && elapsed_ms >= next_step * STEP_MS {
            step_idx.set(next_step + 1);
            if !ids.is_empty() {
                let cycle_pos = next_step % 4;
                if cycle_pos == 3 {
                    store::close_reader();
                } else {
                    let pick = ((next_step / 4) * 3 + cycle_pos) as usize % ids.len().min(8);
                    open_row(&ids[pick]);
                }
            }
        }
        drive_open_mail(scen, out, ids, open_row, started, step_idx);
    });
}

fn finish(scen: Scenario, out: &std::path::Path) {
    let header = match scen {
        Scenario::OpenMail => format!(
            "# frontend=nsh scenario={} settle={}s steps=24x750ms",
            scen.name(),
            SETTLE.as_secs(),
        ),
        Scenario::Scroll | Scenario::ScrollHover => format!(
            "# frontend=nsh scenario={} settle={}s legs={}x{}s distance={}px",
            scen.name(),
            SETTLE.as_secs(),
            LEGS,
            LEG.as_secs(),
            DISTANCE
        ),
    };
    #[cfg(target_os = "macos")]
    {
        let out = out.to_path_buf();
        let _ = dispatch2::DispatchQueue::main().exec_async(move || {
            nsh_platform_macos::bench_finish(&out, &header);
            nsh_platform_macos::quit_app();
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (out, header);
    }
}
