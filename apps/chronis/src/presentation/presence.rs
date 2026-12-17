//! The terminal adapter for the bet guard's `HumanPresence` port (ADR-024 §10).

use std::io::{self, BufRead, IsTerminal, Write};

use crate::{
    domain::bet::{BetPrompt, HumanPresence},
    outln,
};

pub struct TerminalPresence;

impl HumanPresence for TerminalPresence {
    fn stdin_is_terminal(&self) -> bool {
        io::stdin().is_terminal()
    }

    fn stdout_is_terminal(&self) -> bool {
        io::stdout().is_terminal()
    }

    fn env(&self, name: &str) -> Option<String> {
        std::env::var_os(name).map(|v| v.to_string_lossy().into_owned())
    }

    fn show(&mut self, prompt: &BetPrompt) {
        outln!("{} bet {}: {}", prompt.action, prompt.id, prompt.title);
        outln!("  goal {}: {}", prompt.goal_id, prompt.goal_title);
        for link in &prompt.links {
            outln!("  link {link}");
        }
        print!("Type the bet id to confirm: ");
        let _ = io::stdout().flush();
    }

    fn read_line(&mut self) -> Option<String> {
        let mut line = String::new();
        match io::stdin().lock().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => {
                let trimmed = line.strip_suffix('\n').unwrap_or(&line);
                Some(trimmed.strip_suffix('\r').unwrap_or(trimmed).to_string())
            }
        }
    }
}
