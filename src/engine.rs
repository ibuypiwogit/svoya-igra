// Игровой движок «Своей игры»: чистая логика без сети и таймеров.
// Время передаётся параметром now (мс), сервер сам вызывает ReadingDone/Timeout по deadline.
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Normal,
    Cat,
    Safe,
    Auction,
}

#[derive(Clone, Deserialize, Debug)]
pub struct Question {
    pub price: i32,
    #[serde(default)]
    pub kind: Kind,
    pub text: String,
    pub answer: String,
}

#[derive(Clone, Deserialize, Debug)]
pub struct Theme {
    pub name: String,
    pub questions: Vec<Question>,
}

#[derive(Clone, Deserialize, Debug)]
pub struct Round {
    pub name: String,
    pub themes: Vec<Theme>,
}

#[derive(Clone, Deserialize, Debug)]
pub struct Package {
    pub name: String,
    pub rounds: Vec<Round>,
}

#[derive(Clone, Serialize, Debug)]
pub struct Player {
    pub id: String,
    pub name: String,
    pub score: i32,
    pub connected: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Lobby,
    Select,
    CatTransfer,
    Reading,
    Buzzing,
    Answering,
    Reveal,
    Finished,
}

pub struct Settings {
    pub read_ms: u64,
    pub buzz_ms: u64,
    pub answer_ms: u64,
    pub false_start_lock_ms: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { read_ms: 3000, buzz_ms: 10_000, answer_ms: 30_000, false_start_lock_ms: 300 }
    }
}

pub enum Action {
    Join { id: String, name: String },
    Disconnect { id: String },
    Start { by: String },
    Select { by: String, theme: usize, q: usize },
    Transfer { by: String, to: String },
    ReadingDone,
    Buzz { by: String },
    Judge { by: String, correct: bool },
    Timeout,
    Next { by: String },
    Adjust { by: String, target: String, delta: i32 },
}

pub struct Game {
    pub phase: Phase,
    pub host_id: Option<String>,
    pub players: Vec<Player>,
    pub pkg: Package,
    pub settings: Settings,
    pub round: usize,
    pub used: Vec<Vec<bool>>,
    pub chooser: Option<String>,
    pub current: Option<(usize, usize)>,
    pub answerer: Option<String>,
    pub attempted: Vec<String>,
    pub locked_until: HashMap<String, u64>,
    pub deadline: Option<u64>,
}

type Res = Result<(), String>;

fn fresh_used(pkg: &Package, round: usize) -> Vec<Vec<bool>> {
    pkg.rounds[round].themes.iter().map(|t| vec![false; t.questions.len()]).collect()
}

impl Game {
    pub fn new(pkg: Package) -> Game {
        let used = fresh_used(&pkg, 0);
        Game {
            phase: Phase::Lobby,
            host_id: None,
            players: vec![],
            pkg,
            settings: Settings::default(),
            round: 0,
            used,
            chooser: None,
            current: None,
            answerer: None,
            attempted: vec![],
            locked_until: HashMap::new(),
            deadline: None,
        }
    }

    pub fn question(&self) -> &Question {
        let (t, q) = self.current.expect("нет текущего вопроса");
        &self.pkg.rounds[self.round].themes[t].questions[q]
    }

    fn is_host(&self, by: &str) -> bool {
        self.host_id.as_deref() == Some(by)
    }

    fn need_host(&self, by: &str) -> Res {
        if self.is_host(by) { Ok(()) } else { Err("Это действие доступно только ведущему".into()) }
    }

    fn player_mut(&mut self, id: &str) -> Result<&mut Player, String> {
        self.players.iter_mut().find(|p| p.id == id).ok_or_else(|| "Игрок не найден".to_string())
    }

    fn to_reveal(&mut self) {
        if let Some((t, q)) = self.current {
            self.used[t][q] = true;
        }
        self.phase = Phase::Reveal;
        self.answerer = None;
        self.deadline = None;
    }

    fn start_answering(&mut self, id: String, now: u64) {
        self.phase = Phase::Answering;
        self.answerer = Some(id);
        self.deadline = Some(now + self.settings.answer_ms);
    }

    // Неверный ответ или истёкшее время ответа
    fn wrong(&mut self, now: u64) {
        let (price, kind) = {
            let q = self.question();
            (q.price, q.kind)
        };
        let id = self.answerer.take().expect("нет отвечающего");
        if kind != Kind::Safe {
            if let Some(p) = self.players.iter_mut().find(|p| p.id == id) {
                p.score -= price;
            }
        }
        self.attempted.push(id);
        let single = matches!(kind, Kind::Cat | Kind::Safe);
        if single || self.attempted.len() >= self.players.len() {
            self.to_reveal();
        } else {
            self.phase = Phase::Buzzing;
            self.deadline = Some(now + self.settings.buzz_ms);
        }
    }

    pub fn apply(&mut self, a: Action, now: u64) -> Res {
        match a {
            Action::Join { id, name } => {
                let name: String = name.trim().chars().take(24).collect();
                if name.is_empty() {
                    return Err("Пустое имя".into());
                }
                if let Some(p) = self.players.iter_mut().find(|p| p.id == id) {
                    p.connected = true;
                } else {
                    self.players.push(Player { id, name, score: 0, connected: true });
                }
                Ok(())
            }
            Action::Disconnect { id } => {
                if let Some(p) = self.players.iter_mut().find(|p| p.id == id) {
                    p.connected = false;
                }
                Ok(())
            }
            Action::Start { by } => {
                self.need_host(&by)?;
                if self.phase != Phase::Lobby {
                    return Err("Игра уже идёт".into());
                }
                let first = self.players.first().ok_or("Нет игроков")?.id.clone();
                self.chooser = Some(first);
                self.phase = Phase::Select;
                Ok(())
            }
            Action::Select { by, theme, q } => {
                if self.phase != Phase::Select {
                    return Err("Сейчас нельзя выбирать вопрос".into());
                }
                if self.chooser.as_deref() != Some(by.as_str()) {
                    return Err("Сейчас выбирает другой игрок".into());
                }
                let kind = self
                    .pkg.rounds[self.round].themes.get(theme)
                    .and_then(|t| t.questions.get(q))
                    .ok_or("Нет такого вопроса")?
                    .kind;
                if self.used[theme][q] {
                    return Err("Вопрос уже сыгран".into());
                }
                self.current = Some((theme, q));
                self.attempted.clear();
                self.locked_until.clear();
                match kind {
                    Kind::Cat => self.phase = Phase::CatTransfer,
                    Kind::Safe => {
                        let id = self.chooser.clone().unwrap();
                        self.start_answering(id, now);
                    }
                    _ => {
                        // «Аукцион» пока играется как обычный вопрос
                        self.phase = Phase::Reading;
                        self.deadline = Some(now + self.settings.read_ms);
                    }
                }
                Ok(())
            }
            Action::Transfer { by, to } => {
                if self.phase != Phase::CatTransfer {
                    return Err("Сейчас нельзя передавать вопрос".into());
                }
                if self.chooser.as_deref() != Some(by.as_str()) {
                    return Err("Передаёт выбравший игрок".into());
                }
                if to == by {
                    return Err("Нужно выбрать другого игрока".into());
                }
                self.player_mut(&to)?;
                self.start_answering(to, now);
                Ok(())
            }
            Action::ReadingDone => {
                if self.phase == Phase::Reading {
                    self.phase = Phase::Buzzing;
                    self.deadline = Some(now + self.settings.buzz_ms);
                }
                Ok(())
            }
            Action::Buzz { by } => {
                if !self.players.iter().any(|p| p.id == by) {
                    return Ok(()); // ведущий и зрители не жмут
                }
                match self.phase {
                    Phase::Reading => {
                        // фальстарт: короткая блокировка
                        self.locked_until.insert(by, now + self.settings.false_start_lock_ms);
                    }
                    Phase::Buzzing => {
                        let locked = self.locked_until.get(&by).copied().unwrap_or(0);
                        if !self.attempted.contains(&by) && now >= locked {
                            self.start_answering(by, now); // первый нажавший выигрывает
                        }
                    }
                    _ => {}
                }
                Ok(())
            }
            Action::Judge { by, correct } => {
                self.need_host(&by)?;
                if self.phase != Phase::Answering {
                    return Err("Сейчас никто не отвечает".into());
                }
                if correct {
                    let price = self.question().price;
                    let id = self.answerer.clone().unwrap();
                    self.player_mut(&id)?.score += price;
                    self.chooser = Some(id);
                    self.to_reveal();
                } else {
                    self.wrong(now);
                }
                Ok(())
            }
            Action::Timeout => {
                match self.deadline {
                    Some(d) if now >= d => match self.phase {
                        Phase::Buzzing => self.to_reveal(), // никто не нажал
                        Phase::Answering => self.wrong(now), // время ответа вышло
                        _ => {}
                    },
                    _ => {}
                }
                Ok(())
            }
            Action::Next { by } => {
                self.need_host(&by)?;
                if self.phase != Phase::Reveal {
                    return Err("Сначала завершите вопрос".into());
                }
                self.current = None;
                if self.used.iter().all(|r| r.iter().all(|&u| u)) {
                    if self.round + 1 >= self.pkg.rounds.len() {
                        self.phase = Phase::Finished;
                    } else {
                        self.round += 1;
                        self.used = fresh_used(&self.pkg, self.round);
                        self.phase = Phase::Select;
                    }
                } else {
                    self.phase = Phase::Select;
                }
                Ok(())
            }
            Action::Adjust { by, target, delta } => {
                self.need_host(&by)?;
                self.player_mut(&target)?.score += delta;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game() -> Game {
        let pkg: Package = serde_json::from_str(
            r#"{"name":"Т","rounds":[{"name":"Р1","themes":[{"name":"Тема","questions":[
                {"price":100,"text":"В1","answer":"А"},
                {"price":200,"kind":"cat","text":"В2","answer":"Б"}]}]}]}"#,
        )
        .unwrap();
        let mut g = Game::new(pkg);
        g.host_id = Some("host".into());
        g.apply(Action::Join { id: "a".into(), name: "Аня".into() }, 0).unwrap();
        g.apply(Action::Join { id: "b".into(), name: "Боря".into() }, 0).unwrap();
        g.apply(Action::Start { by: "host".into() }, 0).unwrap();
        g
    }

    fn to_buzzing(g: &mut Game) {
        g.apply(Action::Select { by: "a".into(), theme: 0, q: 0 }, 0).unwrap();
        g.apply(Action::ReadingDone, 3000).unwrap();
    }

    #[test]
    fn correct_answer_scores_and_passes_choice() {
        let mut g = game();
        to_buzzing(&mut g);
        g.apply(Action::Buzz { by: "b".into() }, 3500).unwrap();
        g.apply(Action::Judge { by: "host".into(), correct: true }, 4000).unwrap();
        assert_eq!(g.players[1].score, 100);
        assert_eq!(g.chooser.as_deref(), Some("b"));
        assert_eq!(g.phase, Phase::Reveal);
    }

    #[test]
    fn wrong_answer_costs_points_and_reopens_buzzing() {
        let mut g = game();
        to_buzzing(&mut g);
        g.apply(Action::Buzz { by: "a".into() }, 3500).unwrap();
        g.apply(Action::Judge { by: "host".into(), correct: false }, 4000).unwrap();
        assert_eq!(g.players[0].score, -100);
        assert_eq!(g.phase, Phase::Buzzing);
        g.apply(Action::Buzz { by: "a".into() }, 4100).unwrap(); // повторно нельзя
        assert_eq!(g.phase, Phase::Buzzing);
        g.apply(Action::Buzz { by: "b".into() }, 4200).unwrap();
        assert_eq!(g.answerer.as_deref(), Some("b"));
    }

    #[test]
    fn false_start_locks_player_briefly() {
        let mut g = game();
        g.apply(Action::Select { by: "a".into(), theme: 0, q: 0 }, 0).unwrap();
        g.apply(Action::Buzz { by: "a".into() }, 2900).unwrap();
        g.apply(Action::ReadingDone, 3000).unwrap();
        g.apply(Action::Buzz { by: "a".into() }, 3100).unwrap();
        assert_eq!(g.phase, Phase::Buzzing);
        g.apply(Action::Buzz { by: "a".into() }, 3300).unwrap();
        assert_eq!(g.phase, Phase::Answering);
    }

    #[test]
    fn only_host_can_judge() {
        let mut g = game();
        to_buzzing(&mut g);
        g.apply(Action::Buzz { by: "a".into() }, 3500).unwrap();
        assert!(g.apply(Action::Judge { by: "a".into(), correct: true }, 3600).is_err());
    }

    #[test]
    fn nobody_buzzes_then_cat_and_finish() {
        let mut g = game();
        to_buzzing(&mut g);
        g.apply(Action::Timeout, 5000).unwrap();
        assert_eq!(g.phase, Phase::Buzzing); // рано
        g.apply(Action::Timeout, 13_001).unwrap();
        assert_eq!(g.phase, Phase::Reveal);
        g.apply(Action::Next { by: "host".into() }, 14_000).unwrap();
        g.apply(Action::Select { by: "a".into(), theme: 0, q: 1 }, 15_000).unwrap();
        assert_eq!(g.phase, Phase::CatTransfer);
        g.apply(Action::Transfer { by: "a".into(), to: "b".into() }, 15_100).unwrap();
        g.apply(Action::Judge { by: "host".into(), correct: true }, 15_200).unwrap();
        assert_eq!(g.players[1].score, 200);
        g.apply(Action::Next { by: "host".into() }, 15_300).unwrap();
        assert_eq!(g.phase, Phase::Finished);
    }
}
