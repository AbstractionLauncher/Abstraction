use std::env;
use std::io::{self, IsTerminal};

pub(super) struct Theme {
    pub logo: [&'static str; 5],
    pub accent: &'static str,
    pub rule: &'static str,
    pub reset: &'static str,
}

pub(super) const PLAIN: Theme = Theme {
    logo: [""; 5],
    accent: "",
    rule: "",
    reset: "",
};

pub(super) const RGB: Theme = Theme {
    logo: [
        "\x1b[38;2;255;155;128m",
        "\x1b[38;2;255;100;81m",
        "\x1b[38;2;255;64;57m",
        "\x1b[38;2;237;32;43m",
        "\x1b[38;2;203;23;41m",
    ],
    accent: "\x1b[38;2;255;84;72m",
    rule: "\x1b[38;2;114;35;33m",
    reset: "\x1b[0m",
};

pub(super) const INDEXED: Theme = Theme {
    logo: [
        "\x1b[38;5;216m",
        "\x1b[38;5;209m",
        "\x1b[38;5;203m",
        "\x1b[38;5;196m",
        "\x1b[38;5;160m",
    ],
    accent: "\x1b[38;5;203m",
    rule: "\x1b[38;5;88m",
    reset: "\x1b[0m",
};

pub(super) fn stdout() -> &'static Theme {
    if !io::stdout().is_terminal()
        || env::var_os("NO_COLOR").is_some_and(|s| !s.is_empty())
        || env::var_os("TERM").is_some_and(|s| s == "dumb")
    {
        return &PLAIN;
    }
    if matches!(env::var("COLORTERM").as_deref(), Ok("truecolor" | "24bit"))
        || env::var_os("WT_SESSION").is_some_and(|s| !s.is_empty())
        || env::var("TERM").is_ok_and(|s| s.ends_with("-direct"))
    {
        &RGB
    } else {
        &INDEXED
    }
}
