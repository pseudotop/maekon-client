//! Bounded parent-child process-tree attribution (`#14404`).
//!
//! Rolls up descendant `phys_footprint` (falling back to RSS where unavailable)
//! and CPU usage along `ppid` chains to each root application/leader process,
//! with cycle detection, depth cap, strict collection cardinality bounds
//! (`#6266`), and `mask_user_paths` home-path redaction.

use maekon_core::models::system::ProcessTreeFootprint;
use maekon_core::path_redaction::mask_user_paths;
use std::collections::HashMap;

/// Hard upper bound on process snapshots indexed per attribution pass (`#6266`).
pub const MAX_PROCESS_TREE_NODES: usize = 4096;

/// Hard upper bound on distinct root leaders tracked in the aggregation map (`#6266`).
pub const MAX_PROCESS_TREE_ROOTS: usize = 1024;

/// Hard upper bound on the returned Top-K process trees.
pub const MAX_PROCESS_TREE_TOP_N: usize = 256;

/// Maximum `ppid` ancestor hops followed before capping a chain.
pub const MAX_PPID_CHAIN_DEPTH: usize = 32;

/// Platform-neutral process snapshot node fed into [`aggregate_process_trees`].
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessTreeNode {
    pub pid: u32,
    pub ppid: Option<u32>,
    pub name: String,
    pub command: Option<String>,
    /// Native physical footprint in bytes (`proc_pid_rusage` on macOS,
    /// `K32GetProcessMemoryInfo` WorkingSet on Windows). Falls back to
    /// `rss_bytes` when `None`.
    pub phys_footprint_bytes: Option<u64>,
    pub rss_bytes: u64,
    pub cpu_usage: f32,
}

impl ProcessTreeNode {
    #[must_use]
    pub fn effective_phys_footprint(&self) -> u64 {
        self.phys_footprint_bytes.unwrap_or(self.rss_bytes)
    }
}

struct RootAccumulator<'a> {
    root_node: &'a ProcessTreeNode,
    descendant_count: u32,
    phys_footprint_bytes: u64,
    rss_bytes: u64,
    cpu_usage: f32,
}

/// Resolve the canonical root leader PID for `start_pid` by walking `ppid` links.
///
/// Stops before PID `0` / PID `1` (`launchd`/`systemd`/`init`) so independent
/// user applications are never collapsed into the OS init process, caps walks at
/// [`MAX_PPID_CHAIN_DEPTH`], and breaks `ppid` cycles deterministically by
/// electing the minimum PID in the cycle.
#[must_use]
pub fn resolve_root_pid(start_pid: u32, node_map: &HashMap<u32, &ProcessTreeNode>) -> u32 {
    let mut visited: Vec<u32> = Vec::with_capacity(MAX_PPID_CHAIN_DEPTH + 1);
    let mut curr = start_pid;

    for _ in 0..MAX_PPID_CHAIN_DEPTH {
        visited.push(curr);
        let Some(node) = node_map.get(&curr) else {
            return curr;
        };
        let Some(ppid) = node.ppid else {
            return curr;
        };
        // Stop before kernel/init PIDs (0 and 1) and missing parents.
        if ppid <= 1 || !node_map.contains_key(&ppid) {
            return curr;
        }
        if ppid == curr {
            return curr;
        }
        if let Some(cycle_start) = visited.iter().position(|&seen| seen == ppid) {
            return visited[cycle_start..].iter().copied().min().unwrap_or(curr);
        }
        curr = ppid;
    }

    curr
}

/// Roll up descendant physical footprint, RSS, and CPU usage onto root leader
/// processes with cycle detection, depth cap, bounded cardinality (`#6266`),
/// home-path masking, and deterministic Top-K ranking.
#[must_use]
pub fn aggregate_process_trees(
    nodes: &[ProcessTreeNode],
    top_n: usize,
) -> Vec<ProcessTreeFootprint> {
    if top_n == 0 {
        return Vec::new();
    }
    let effective_top_n = top_n.min(MAX_PROCESS_TREE_TOP_N);

    // Strictly bound intake map cardinality to prevent unbounded memory growth
    // under PID-flood conditions (#6266).
    let bounded_len = nodes.len().min(MAX_PROCESS_TREE_NODES);
    let mut node_map: HashMap<u32, &ProcessTreeNode> = HashMap::with_capacity(bounded_len);
    for node in nodes.iter().take(bounded_len) {
        if node.pid == 0 {
            continue;
        }
        node_map.entry(node.pid).or_insert(node);
    }

    let mut roots: HashMap<u32, RootAccumulator<'_>> =
        HashMap::with_capacity(node_map.len().min(MAX_PROCESS_TREE_ROOTS));

    for node in nodes.iter().take(bounded_len) {
        if node.pid == 0 {
            continue;
        }
        // Skip duplicate PID entries beyond the first occurrence stored in `node_map`.
        if !std::ptr::eq(*node_map.get(&node.pid).unwrap_or(&node), node) {
            continue;
        }

        let root_pid = resolve_root_pid(node.pid, &node_map);
        let root_node = node_map.get(&root_pid).copied().unwrap_or(node);

        let entry = match roots.get_mut(&root_pid) {
            Some(existing) => existing,
            None => {
                if roots.len() >= MAX_PROCESS_TREE_ROOTS {
                    continue;
                }
                roots.entry(root_pid).or_insert(RootAccumulator {
                    root_node,
                    descendant_count: 0,
                    phys_footprint_bytes: 0,
                    rss_bytes: 0,
                    cpu_usage: 0.0,
                })
            }
        };

        entry.phys_footprint_bytes = entry
            .phys_footprint_bytes
            .saturating_add(node.effective_phys_footprint());
        entry.rss_bytes = entry.rss_bytes.saturating_add(node.rss_bytes);
        if node.cpu_usage.is_finite() {
            entry.cpu_usage += node.cpu_usage.max(0.0);
        }
        if node.pid != root_pid {
            entry.descendant_count = entry.descendant_count.saturating_add(1);
        }
    }

    let mut footprints: Vec<ProcessTreeFootprint> = roots
        .into_iter()
        .map(|(root_pid, acc)| ProcessTreeFootprint {
            root_pid,
            root_name: mask_user_paths(&acc.root_node.name),
            root_command: acc.root_node.command.as_deref().map(mask_user_paths),
            descendant_count: acc.descendant_count,
            phys_footprint_bytes: acc.phys_footprint_bytes,
            rss_bytes: acc.rss_bytes,
            cpu_usage: acc.cpu_usage,
        })
        .collect();

    footprints.sort_by(|a, b| {
        b.phys_footprint_bytes
            .cmp(&a.phys_footprint_bytes)
            .then_with(|| b.rss_bytes.cmp(&a.rss_bytes))
            .then_with(|| b.cpu_usage.total_cmp(&a.cpu_usage))
            .then_with(|| a.root_pid.cmp(&b.root_pid))
    });
    footprints.truncate(effective_top_n);
    footprints
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(
        pid: u32,
        ppid: Option<u32>,
        name: &str,
        command: Option<&str>,
        phys: Option<u64>,
        rss: u64,
        cpu: f32,
    ) -> ProcessTreeNode {
        ProcessTreeNode {
            pid,
            ppid,
            name: name.to_string(),
            command: command.map(str::to_string),
            phys_footprint_bytes: phys,
            rss_bytes: rss,
            cpu_usage: cpu,
        }
    }

    #[test]
    fn tree_rollup_stops_at_pid_one_uses_phys_footprint_with_rss_fallback_and_masks_paths() {
        let nodes = vec![
            // PID 0 (kernel idle) must be ignored completely.
            node(0, None, "kernel_idle", None, Some(9_999), 9_999, 99.0),
            // Init / launchd (PID 1) must NOT swallow independent app roots.
            node(
                1,
                Some(0),
                "launchd",
                Some("/sbin/launchd"),
                Some(10),
                10,
                0.1,
            ),
            // App A (parent = PID 1) with two descendants; child 2 lacks phys_footprint -> RSS fallback.
            node(
                100,
                Some(1),
                "/Users/alice/Code",
                Some("/Users/alice/Applications/Code.app/Contents/MacOS/Electron"),
                Some(300),
                400,
                5.0,
            ),
            node(101, Some(100), "Code Helper", None, Some(200), 250, 12.5),
            node(102, Some(101), "Code Worker", None, None, 150, 2.5),
            // Independent App B (parent = PID 1) with Linux home path + non-finite/negative CPU children.
            node(
                200,
                Some(1),
                "firefox",
                Some("/home/bob/bin/firefox"),
                Some(500),
                600,
                3.0,
            ),
            node(201, Some(200), "ff-nan", None, Some(0), 0, f32::NAN),
            node(202, Some(200), "ff-inf", None, Some(0), 0, f32::INFINITY),
            node(203, Some(200), "ff-neg", None, Some(0), 0, -10.0),
        ];

        assert!(aggregate_process_trees(&nodes, 0).is_empty());
        assert!(aggregate_process_trees(&[], 5).is_empty());

        let result = aggregate_process_trees(&nodes, 10);
        assert_eq!(
            result.len(),
            3,
            "PID 1, App A, and App B must stay distinct (PID 0 excluded)"
        );

        // App A total phys_footprint = 300 + 200 + 150 (RSS fallback) = 650 > App B (500).
        assert_eq!(result[0].root_pid, 100);
        assert_eq!(result[0].descendant_count, 2);
        assert_eq!(result[0].phys_footprint_bytes, 650);
        assert_eq!(result[0].rss_bytes, 800);
        assert!((result[0].cpu_usage - 20.0).abs() < 1e-4);
        assert_eq!(result[0].root_name, "/Users/[USER]/Code");
        assert_eq!(
            result[0].root_command.as_deref(),
            Some("/Users/[USER]/Applications/Code.app/Contents/MacOS/Electron")
        );
        assert!(!result[0].root_name.contains("alice"));

        assert_eq!(result[1].root_pid, 200);
        assert_eq!(result[1].descendant_count, 3);
        assert_eq!(result[1].phys_footprint_bytes, 500);
        assert!(
            (result[1].cpu_usage - 3.0).abs() < 1e-4,
            "NaN, +INFINITY, and negative CPU values must be ignored"
        );
        assert_eq!(
            result[1].root_command.as_deref(),
            Some("/home/[USER]/bin/firefox")
        );
        assert!(!result[1].root_command.as_deref().unwrap().contains("bob"));

        assert_eq!(result[2].root_pid, 1);
        assert_eq!(result[2].descendant_count, 0);
    }

    #[test]
    fn tree_rollup_breaks_ppid_cycles_deterministically_without_infinite_loop() {
        let nodes = vec![
            node(30, Some(20), "cyc-c", None, Some(100), 100, 1.0),
            node(20, Some(10), "cyc-b", None, Some(100), 100, 2.0),
            node(
                10,
                Some(30),
                "cyc-a",
                Some(r"C:\Users\carol\cyc.exe"),
                Some(100),
                100,
                3.0,
            ),
            node(40, Some(30), "cyc-child", None, Some(50), 50, 4.0),
            node(50, Some(50), "self-loop", None, Some(75), 75, 0.5),
        ];

        let result = aggregate_process_trees(&nodes, 10);
        assert_eq!(result.len(), 2);

        assert_eq!(result[0].root_pid, 10);
        assert_eq!(result[0].descendant_count, 3);
        assert_eq!(result[0].phys_footprint_bytes, 350);
        assert!((result[0].cpu_usage - 10.0).abs() < 1e-4);
        assert_eq!(
            result[0].root_command.as_deref(),
            Some(r"C:\Users\[USER]\cyc.exe")
        );

        assert_eq!(result[1].root_pid, 50);
        assert_eq!(result[1].descendant_count, 0);
        assert_eq!(result[1].phys_footprint_bytes, 75);
    }

    #[test]
    fn tree_rollup_caps_deep_chains_at_max_ppid_chain_depth() {
        let chain_len = (MAX_PPID_CHAIN_DEPTH + 5) as u32;
        let nodes: Vec<ProcessTreeNode> = (0..chain_len)
            .map(|i| {
                let pid = 100 + i;
                let ppid = if i == 0 { Some(1) } else { Some(pid - 1) };
                node(pid, ppid, "chain", None, Some(10), 10, 0.1)
            })
            .collect();
        let map: HashMap<u32, &ProcessTreeNode> = nodes.iter().map(|n| (n.pid, n)).collect();

        let deepest_pid = 100 + chain_len - 1;
        let resolved = resolve_root_pid(deepest_pid, &map);
        assert_eq!(resolved, deepest_pid - MAX_PPID_CHAIN_DEPTH as u32);
    }

    #[test]
    fn tree_rollup_enforces_cardinality_and_top_n_flood_bounds() {
        let flood_count = (MAX_PROCESS_TREE_NODES + 500) as u32;
        let nodes: Vec<ProcessTreeNode> = (2..2 + flood_count)
            .map(|pid| {
                node(
                    pid,
                    Some(1),
                    "flood",
                    None,
                    Some(u64::from(pid)),
                    u64::from(pid),
                    0.1,
                )
            })
            .collect();

        let result = aggregate_process_trees(&nodes, usize::MAX);
        assert_eq!(result.len(), MAX_PROCESS_TREE_TOP_N);
        assert!(result.len() <= MAX_PROCESS_TREE_ROOTS);
        for pair in result.windows(2) {
            assert!(pair[0].phys_footprint_bytes >= pair[1].phys_footprint_bytes);
        }
    }
}
