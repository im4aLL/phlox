//! Lightweight cross-platform (macOS / Linux) process-tree resident memory (RSS) sampling.

use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Command;

/// Snapshot of running OS processes mapping each PID to its parent PID and resident memory (RSS).
#[derive(Debug, Clone, Default)]
pub struct ProcessMemorySnapshot {
    rss_bytes_by_pid: HashMap<u32, u64>,
    children_by_ppid: HashMap<u32, Vec<u32>>,
}

impl ProcessMemorySnapshot {
    /// Captures a live process-table RSS snapshot via `ps -eo pid=,ppid=,rss=`.
    ///
    /// Returns `None` if `ps` fails to execute or returns a non-zero exit status.
    pub fn capture() -> Option<Self> {
        let output = Command::new("ps")
            .args(["-eo", "pid=,ppid=,rss="])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        Some(Self::parse_ps_output(&stdout))
    }

    /// Parses the whitespace-delimited `pid ppid rss_kib` lines emitted by `ps -eo pid=,ppid=,rss=`.
    pub fn parse_ps_output(output: &str) -> Self {
        let mut rss_bytes_by_pid = HashMap::new();
        let mut children_by_ppid: HashMap<u32, Vec<u32>> = HashMap::new();

        for line in output.lines() {
            let mut parts = line.split_whitespace();
            let (Some(pid_str), Some(ppid_str), Some(rss_str)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };

            let (Ok(pid), Ok(ppid), Ok(rss_kib)) = (
                pid_str.parse::<u32>(),
                ppid_str.parse::<u32>(),
                rss_str.parse::<u64>(),
            ) else {
                continue;
            };

            rss_bytes_by_pid.insert(pid, rss_kib.saturating_mul(1024));
            if ppid != pid {
                children_by_ppid.entry(ppid).or_default().push(pid);
            }
        }

        Self {
            rss_bytes_by_pid,
            children_by_ppid,
        }
    }

    /// Returns the resident memory in bytes for a single `pid`, if present in the snapshot.
    pub fn rss_bytes(&self, pid: u32) -> Option<u64> {
        self.rss_bytes_by_pid.get(&pid).copied()
    }

    /// Returns the summed resident memory in bytes of `root_pid` and all descendant processes.
    pub fn tree_rss_bytes(&self, root_pid: u32) -> Option<u64> {
        self.combined_tree_rss_bytes(&[root_pid])
    }

    /// Returns the deduplicated summed resident memory in bytes across all process trees rooted
    /// at `root_pids`.
    ///
    /// Returns `None` if none of the requested root PIDs were found in the snapshot.
    pub fn combined_tree_rss_bytes(&self, root_pids: &[u32]) -> Option<u64> {
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        let mut found_any = false;

        for &pid in root_pids {
            if self.rss_bytes_by_pid.contains_key(&pid) && visited.insert(pid) {
                found_any = true;
                queue.push_back(pid);
            }
        }

        if !found_any {
            return None;
        }

        let mut total_bytes = 0u64;
        while let Some(pid) = queue.pop_front() {
            if let Some(&rss) = self.rss_bytes_by_pid.get(&pid) {
                total_bytes = total_bytes.saturating_add(rss);
            }
            if let Some(children) = self.children_by_ppid.get(&pid) {
                for &child in children {
                    if visited.insert(child) {
                        queue.push_back(child);
                    }
                }
            }
        }

        Some(total_bytes)
    }
}

/// Samples the resident memory (RSS) in bytes of the current process via `ps -o rss= -p <pid>`.
pub fn current_process_rss_bytes() -> Option<u64> {
    let pid = std::process::id().to_string();
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()
        .map(|kib| kib.saturating_mul(1024))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ps_output_and_sums_process_trees_without_double_counting() {
        let sample = "\
  100    1   5120
  200  100  20480
  201  200  10240
  202  200  15360
  300  100  40960
  999    1   8192
";
        let snapshot = ProcessMemorySnapshot::parse_ps_output(sample);

        assert_eq!(snapshot.rss_bytes(100), Some(5120 * 1024));
        assert_eq!(
            snapshot.tree_rss_bytes(200),
            Some((20480 + 10240 + 15360) * 1024)
        );
        // Combining parent (100) and descendant (200) must not double-count 200/201/202.
        assert_eq!(
            snapshot.combined_tree_rss_bytes(&[100, 200, 300]),
            Some((5120 + 20480 + 10240 + 15360 + 40960) * 1024)
        );
        assert_eq!(snapshot.tree_rss_bytes(77777), None);
    }

    #[test]
    fn samples_current_process_rss_on_host() {
        let rss = current_process_rss_bytes();
        assert!(rss.is_some_and(|bytes| bytes > 0));
    }
}
