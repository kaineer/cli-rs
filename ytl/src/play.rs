//! Проигрывание через `mplayer` с прогресс-баром.
//!
//! Длительность — из `ffprobe` (у mplayer на VBR/mp3 часто врёт).
//! Позиция — свои часы с учётом паузы и seek.

use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

/// Ширина заполняемой части бара в брайль-ячейках (без скобок).
const BAR_WIDTH: usize = 28;
/// Полный набор точек и «половинка» (левая половина ячейки).
const BRAILLE_FULL: char = '⣿';
const BRAILLE_HALF: char = '⡇';

/// Часы воспроизведения: wall-clock, не вывод mplayer.
struct Clock {
    /// Позиция (сек) в момент `origin`.
    base: f64,
    /// Когда зафиксировали `base`.
    origin: Instant,
    /// Если Some — на паузе с этого момента.
    paused_at: Option<Instant>,
}

impl Clock {
    fn new() -> Self {
        Self {
            base: 0.0,
            origin: Instant::now(),
            paused_at: None,
        }
    }

    fn position(&self) -> f64 {
        let elapsed = match self.paused_at {
            Some(p) => p.saturating_duration_since(self.origin),
            None => self.origin.elapsed(),
        };
        self.base + elapsed.as_secs_f64()
    }

    fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    fn toggle_pause(&mut self) {
        if let Some(p) = self.paused_at.take() {
            // Снимаем паузу: замораживаем позицию и перезапускаем отсчёт.
            self.base += p.saturating_duration_since(self.origin).as_secs_f64();
            self.origin = Instant::now();
        } else {
            self.paused_at = Some(Instant::now());
        }
    }

    /// Абсолютный seek; при паузе остаёмся на паузе.
    fn seek_to(&mut self, pos: f64) {
        self.base = pos.max(0.0);
        self.origin = Instant::now();
        if self.paused_at.is_some() {
            self.paused_at = Some(Instant::now());
        }
    }

    fn seek_by(&mut self, delta: f64, duration: f64) {
        let target = if duration > 0.0 {
            (self.position() + delta).clamp(0.0, duration)
        } else {
            (self.position() + delta).max(0.0)
        };
        self.seek_to(target);
    }
}

pub fn play_mp3_titled(path: &Path, title: Option<&str>) -> Result<()> {
    if !path.is_file() {
        bail!("нет файла {}", path.display());
    }

    let label = title.map(str::to_string).unwrap_or_else(|| {
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("playing")
            .to_string()
    });

    let duration = probe_duration(path).unwrap_or(0.0);

    let mut child = Command::new("mplayer")
        .args(["-slave", "-quiet", "-vo", "null"])
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("запуск mplayer (нужен в PATH)")?;

    let mut stdin = child.stdin.take().context("stdin mplayer")?;
    let stdout = child.stdout.take().context("stdout mplayer")?;

    // Сливаем stdout, чтобы pipe не забил буфер; содержимое не используем.
    thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for _ in reader.lines() {}
    });

    enable_raw_mode().ok();

    let mut clock = Clock::new();
    let mut last_draw = Instant::now()
        .checked_sub(std::time::Duration::from_secs(1))
        .unwrap_or_else(Instant::now);

    println!("{label}");
    let _ = io::stdout().flush();
    draw_bar(clock.position(), duration, clock.is_paused());

    loop {
        if last_draw.elapsed() >= std::time::Duration::from_millis(100) {
            draw_bar(
                display_pos(clock.position(), duration),
                duration,
                clock.is_paused(),
            );
            last_draw = Instant::now();
        }

        if event::poll(std::time::Duration::from_millis(50)).unwrap_or(false) {
            if let Ok(Event::Key(key)) = event::read() {
                if key.kind == KeyEventKind::Press {
                    match key.code {
                        KeyCode::Char('q') | KeyCode::Esc => {
                            let _ = writeln!(stdin, "quit");
                            let _ = stdin.flush();
                            break;
                        }
                        KeyCode::Char(' ') => {
                            let _ = writeln!(stdin, "pause");
                            let _ = stdin.flush();
                            clock.toggle_pause();
                            let pos = display_pos(clock.position(), duration);
                            draw_bar(pos, duration, clock.is_paused());
                        }
                        KeyCode::Char('k') | KeyCode::Left => {
                            clock.seek_by(-10.0, duration);
                            let _ = writeln!(stdin, "seek {} 2", clock.position());
                            let _ = stdin.flush();
                        }
                        KeyCode::Char('j') | KeyCode::Right => {
                            clock.seek_by(10.0, duration);
                            let _ = writeln!(stdin, "seek {} 2", clock.position());
                            let _ = stdin.flush();
                        }
                        KeyCode::Char('h') => {
                            clock.seek_by(-60.0, duration);
                            let _ = writeln!(stdin, "seek {} 2", clock.position());
                            let _ = stdin.flush();
                        }
                        KeyCode::Char('l') => {
                            clock.seek_by(60.0, duration);
                            let _ = writeln!(stdin, "seek {} 2", clock.position());
                            let _ = stdin.flush();
                        }
                        _ => {}
                    }
                }
            }
        }

        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(_) => break,
        }
    }

    let _ = child.wait();
    disable_raw_mode().ok();
    println!();
    Ok(())
}

fn display_pos(pos: f64, duration: f64) -> f64 {
    if duration > 0.0 {
        pos.min(duration)
    } else {
        pos
    }
}

/// Длительность файла в секундах через ffprobe.
fn probe_duration(path: &Path) -> Result<f64> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=nw=1:nk=1",
        ])
        .arg(path)
        .output()
        .context("запуск ffprobe (нужен в PATH)")?;

    if !output.status.success() {
        bail!(
            "ffprobe не смог прочитать длительность: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let value = text
        .trim()
        .parse::<f64>()
        .with_context(|| format!("разбор длительности: {text:?}"))?;
    if value <= 0.0 {
        bail!("ffprobe вернул неположительную длительность: {value}");
    }
    Ok(value)
}

fn draw_bar(pos: f64, len: f64, paused: bool) {
    let ratio = if len > 0.0 {
        (pos / len).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let bar = braille_bar(ratio, BAR_WIDTH);

    // Nerd Font / PUA: play , pause 
    let mark = if paused { '' } else { '' };
    let line = format!(
        "{mark} [{bar}] {} / {}",
        format_time(pos),
        if len > 0.0 {
            format_time(len)
        } else {
            "--:--".into()
        }
    );

    print!("\r\x1b[2K{line}");
    let _ = io::stdout().flush();
}

/// Бар: `⣿` — пройдено, `⡇` — текущая (неполная) клетка, пробел — остаток.
fn braille_bar(ratio: f64, width: usize) -> String {
    let ratio = ratio.clamp(0.0, 1.0);
    let mut bar = String::with_capacity(width * 3);

    if ratio <= 0.0 {
        for _ in 0..width {
            bar.push(' ');
        }
        return bar;
    }
    if ratio >= 1.0 {
        for _ in 0..width {
            bar.push(BRAILLE_FULL);
        }
        return bar;
    }

    let full = (ratio * width as f64).floor() as usize;
    let full = full.min(width.saturating_sub(1));
    for i in 0..width {
        if i < full {
            bar.push(BRAILLE_FULL);
        } else if i == full {
            bar.push(BRAILLE_HALF);
        } else {
            bar.push(' ');
        }
    }
    bar
}

fn format_time(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_time_examples() {
        assert_eq!(format_time(15.3), "0:15");
        assert_eq!(format_time(823.0), "13:43");
        assert_eq!(format_time(3661.0), "1:01:01");
    }

    #[test]
    fn braille_bar_edges() {
        assert_eq!(braille_bar(0.0, 4), "    ");
        assert_eq!(braille_bar(1.0, 4), "⣿⣿⣿⣿");
        assert_eq!(braille_bar(0.5, 4), "⣿⣿⡇ ");
    }

    #[test]
    fn clock_pause_and_seek() {
        let mut clock = Clock::new();
        clock.seek_to(100.0);
        assert!((clock.position() - 100.0).abs() < 0.05);
        clock.toggle_pause();
        assert!(clock.is_paused());
        let p = clock.position();
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!((clock.position() - p).abs() < 0.01);
        clock.seek_by(10.0, 200.0);
        assert!((clock.position() - 110.0).abs() < 0.05);
        assert!(clock.is_paused());
    }
}
