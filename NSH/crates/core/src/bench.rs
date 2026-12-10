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
}

impl Scenario {
    pub fn name(self) -> &'static str {
        match self {
            Self::Scroll => "scroll",
            Self::ScrollHover => "scroll-hover",
        }
    }
}

pub fn scenario() -> Option<Scenario> {
    match std::env::var("MAILSTREAM_BENCH").ok()?.as_str() {
        "scroll" => Some(Scenario::Scroll),
        "scroll-hover" => Some(Scenario::ScrollHover),
        _ => None,
    }
}

pub fn requested() -> bool {
    scenario().is_some()
}

/// Attaches the benchmark scroll driver to the virtual conversation list once per process.
pub fn attach_list(list_ref: &ElementRef, row_ids: impl Fn() -> Vec<String> + 'static) {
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
    let launched = Instant::now();

    spawn(async move {
        timer(SETTLE).await;
        // Wait until the list actually has enough rows to scroll across DISTANCE.
        loop {
            if row_ids().len() >= 20 || launched.elapsed() >= Duration::from_secs(20) {
                break;
            }
            timer(Duration::from_millis(200)).await;
        }
        let ids = row_ids();
        let started = Instant::now();
        #[cfg(target_os = "macos")]
        nsh_platform_macos::bench_start();

        let step_count = Rc::new(Cell::new(0u64));
        drive_frame(scen, out, list_ref, ids, started, step_count);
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

fn finish(scen: Scenario, out: &std::path::Path) {
    let header = format!(
        "# frontend=nsh scenario={} settle={}s legs={}x{}s distance={}px",
        scen.name(),
        SETTLE.as_secs(),
        LEGS,
        LEG.as_secs(),
        DISTANCE
    );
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
