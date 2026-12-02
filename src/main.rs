// «Своя игра»: один .exe, внутри сервер (axum + WebSocket) и встроенная веб-страница.
// Ведущий и игроки подключаются через браузер: http://<IP этого компьютера>:3737
mod engine;

use axum::{
    Router,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::{Html, IntoResponse},
    routing::get,
};
use engine::*;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::{
    net::UdpSocket,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::broadcast;

const DEFAULT_PORT: u16 = 3737;

struct App {
    game: Mutex<Game>,
    tx: broadcast::Sender<()>,
    t0: Instant,
}

impl App {
    fn now(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMsg {
    Hello { id: String, name: String, role: String },
    Start,
    Select { theme: usize, q: usize },
    Transfer { to: String },
    Buzz,
    Judge { correct: bool },
    Next,
    Adjust { target: String, delta: i32 },
}

fn handle(app: &App, my: &mut Option<String>, m: ClientMsg) -> Result<(), String> {
    let now = app.now();
    {
        let mut g = app.game.lock().unwrap();
        match m {
            ClientMsg::Hello { id, name, role } => {
                match role.as_str() {
                    "host" => {
                        if matches!(&g.host_id, Some(h) if *h != id) {
                            return Err("Ведущий уже есть".into());
                        }
                        g.host_id = Some(id.clone());
                    }
                    "player" => g.apply(Action::Join { id: id.clone(), name }, now)?,
                    _ => {}
                }
                *my = Some(id);
            }
            other => {
                let by = my.clone().ok_or("Сначала представьтесь")?;
                let a = match other {
                    ClientMsg::Start => Action::Start { by },
                    ClientMsg::Select { theme, q } => Action::Select { by, theme, q },
                    ClientMsg::Transfer { to } => Action::Transfer { by, to },
                    ClientMsg::Buzz => Action::Buzz { by },
                    ClientMsg::Judge { correct } => Action::Judge { by, correct },
                    ClientMsg::Next => Action::Next { by },
                    ClientMsg::Adjust { target, delta } => Action::Adjust { by, target, delta },
                    ClientMsg::Hello { .. } => unreachable!(),
                };
                g.apply(a, now)?;
            }
        }
    }
    let _ = app.tx.send(());
    Ok(())
}

// Что видит конкретный клиент. Правильный ответ скрыт от игроков до показа.
fn view(app: &App, me: Option<&str>) -> String {
    let g = app.game.lock().unwrap();
    let now = app.now();
    let is_host = me.is_some() && g.host_id.as_deref() == me;
    let round = &g.pkg.rounds[g.round];
    let themes: Vec<_> = round
        .themes
        .iter()
        .enumerate()
        .map(|(ti, t)| {
            let qs: Vec<_> = t
                .questions
                .iter()
                .enumerate()
                .map(|(qi, q)| json!({"price": q.price, "used": g.used[ti][qi]}))
                .collect();
            json!({"name": t.name, "qs": qs})
        })
        .collect();
    let current = g.current.map(|(t, q)| {
        let qq = &round.themes[t].questions[q];
        let show = is_host || g.phase == Phase::Reveal;
        json!({
            "text": qq.text,
            "kind": qq.kind,
            "price": qq.price,
            "answer": if show { Some(qq.answer.clone()) } else { None },
        })
    });
    json!({
        "phase": g.phase,
        "round_name": round.name,
        "themes": themes,
        "players": g.players,
        "chooser": g.chooser,
        "answerer": g.answerer,
        "attempted": g.attempted,
        "is_host": is_host,
        "has_host": g.host_id.is_some(),
        "current": current,
        "left_ms": g.deadline.map(|d| d.saturating_sub(now)),
    })
    .to_string()
}

async fn ws_handler(ws: WebSocketUpgrade, State(app): State<Arc<App>>) -> impl IntoResponse {
    ws.on_upgrade(move |s| client(s, app))
}

async fn client(socket: WebSocket, app: Arc<App>) {
    let (mut sink, mut stream) = socket.split();
    let mut rx = app.tx.subscribe();
    let mut my: Option<String> = None;
    let _ = sink.send(Message::Text(view(&app, None).into())).await;

    loop {
        tokio::select! {
            incoming = stream.next() => {
                let Some(Ok(msg)) = incoming else { break };
                match msg {
                    Message::Text(t) => {
                        let res = match serde_json::from_str::<ClientMsg>(t.as_str()) {
                            Ok(m) => handle(&app, &mut my, m),
                            Err(_) => Err("Непонятное сообщение".into()),
                        };
                        if let Err(e) = res {
                            let _ = sink.send(Message::Text(json!({"error": e}).to_string().into())).await;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            changed = rx.recv() => {
                if matches!(changed, Err(broadcast::error::RecvError::Closed)) { break; }
                let v = view(&app, my.as_deref());
                if sink.send(Message::Text(v.into())).await.is_err() { break; }
            }
        }
    }

    if let Some(id) = my {
        let now = app.now();
        let _ = app.game.lock().unwrap().apply(Action::Disconnect { id }, now);
        let _ = app.tx.send(());
    }
}

fn lan_ip() -> String {
    // Узнаём локальный адрес без отправки данных
    UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("8.8.8.8:80").map(|_| s))
        .and_then(|s| s.local_addr())
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "localhost".into())
}

#[tokio::main]
async fn main() {
    let pkg: Package = serde_json::from_str(include_str!("pack.json")).expect("pack.json");
    let (tx, _) = broadcast::channel(64);
    let app = Arc::new(App { game: Mutex::new(Game::new(pkg)), tx, t0: Instant::now() });

    // Таймеры: раз в 100 мс проверяем deadline
    let ticker = app.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_millis(100));
        loop {
            iv.tick().await;
            let changed = {
                let mut g = ticker.game.lock().unwrap();
                let now = ticker.now();
                match g.deadline {
                    Some(d) if now >= d => {
                        let a = if g.phase == Phase::Reading { Action::ReadingDone } else { Action::Timeout };
                        g.apply(a, now).is_ok()
                    }
                    _ => false,
                }
            };
            if changed {
                let _ = ticker.tx.send(());
            }
        }
    });

    let router = Router::new()
        .route("/", get(|| async { Html(include_str!("index.html")) }))
        .route("/ws", get(ws_handler))
        .with_state(app);

    // Хостинги передают порт через переменную PORT
    let port: u16 = std::env::var("PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_PORT);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await.expect("порт занят");
    println!("Своя игра запущена.");
    println!("  Ведущий:  http://localhost:{port}");
    println!("  Игроки:   http://{}:{port}", lan_ip());
    if cfg!(windows) { let _ = std::process::Command::new("cmd").args(["/C", "start", "", &format!("http://localhost:{port}")]).spawn(); }
    axum::serve(listener, router).await.unwrap();
}
