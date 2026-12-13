//! Pure parsers for Linux `/proc` text, kept platform-neutral so they are
//! tested on every host.

/// `PF_KTHREAD` in `/proc/<pid>/stat` field 9.
pub const PF_KTHREAD: u64 = 0x0020_0000;

/// The fields of `/proc/<pid>/stat` this crate uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcStat {
    pub comm: String,
    pub state: char,
    pub flags: u64,
    /// Field 22, clock ticks after boot.
    pub start_ticks: u64,
}

impl ProcStat {
    /// `comm` sits in parentheses and may itself contain spaces and `)`, so
    /// the fields after it are located from the last `)`.
    pub fn parse(stat: &str) -> Option<Self> {
        let open = stat.find('(')?;
        let close = stat.rfind(')')?;
        let comm = stat.get(open + 1..close)?.to_string();
        let rest: Vec<&str> = stat.get(close + 1..)?.split_whitespace().collect();
        // `rest[0]` is field 3 (state), so field N is `rest[N - 3]`.
        let state = rest.first()?.chars().next()?;
        let flags = rest.get(9 - 3)?.parse().ok()?;
        let start_ticks = rest.get(22 - 3)?.parse().ok()?;
        Some(Self {
            comm,
            state,
            flags,
            start_ticks,
        })
    }

    pub fn is_kernel_thread(&self) -> bool {
        self.flags & PF_KTHREAD != 0
    }

    /// Zombie or dead: the process has exited even if its entry remains.
    pub fn has_exited(&self) -> bool {
        matches!(self.state, 'Z' | 'X' | 'x')
    }
}

/// `btime` from `/proc/stat`: boot time in Unix seconds.
pub fn parse_boot_time(proc_stat: &str) -> Option<u64> {
    proc_stat
        .lines()
        .find_map(|line| line.strip_prefix("btime "))
        .and_then(|value| value.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_survives_hostile_comm() {
        let stat = "4242 (evil) (name) x) S 1 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 10 18446744073709551615";
        let parsed = ProcStat::parse(stat).unwrap();
        assert_eq!(parsed.comm, "evil) (name) x");
        assert_eq!(parsed.state, 'S');
        assert_eq!(parsed.flags, 4_194_560);
        assert_eq!(parsed.start_ticks, 987_654);
        assert!(!parsed.is_kernel_thread());
        assert!(ProcStat::parse("garbage").is_none());
    }

    #[test]
    fn kernel_threads_and_zombies_are_recognised() {
        let kthread =
            "2 (kthreadd) S 0 0 0 0 -1 2129984 0 0 0 0 0 0 0 0 20 0 1 0 2 0 0 18446744073709551615";
        let parsed = ProcStat::parse(kthread).unwrap();
        assert!(parsed.is_kernel_thread());
        let zombie = "77 (sleep) Z 1 77 77 0 -1 4194572 0 0 0 0 0 0 0 0 20 0 1 0 500 0 0 18446744073709551615";
        assert!(ProcStat::parse(zombie).unwrap().has_exited());
    }

    #[test]
    fn boot_time_is_read_from_proc_stat() {
        let text = "cpu  1 2 3\nintr 0\nbtime 1700000000\nprocesses 10\n";
        assert_eq!(parse_boot_time(text), Some(1_700_000_000));
        assert_eq!(parse_boot_time("cpu 1\n"), None);
    }
}
