// SPDX-License-Identifier: Apache-2.0
//! Open Sound Control for a house that is made up, to try other programs against it:
//! `osc PORT SENDER-ADDRESS FEEDBACK-PORT view|control`. Prints each command.
use cassist_engine::osc::{
    control::{Access, Command, Group, Input, Output, Route, Router, State, Transport},
    server::{Sender, Server},
};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

struct House {
    /// Another one after each change.
    state: Mutex<Arc<State>>,
    news: watch::Sender<u64>,
}

impl Router for House {
    fn state(&self) -> Arc<State> {
        Arc::clone(&self.state.lock().expect("no panic"))
    }

    fn apply(&self, command: Command) -> Result<(), &'static str> {
        println!("{command:?}");
        let mut state = self.state.lock().expect("no panic");
        let state = Arc::make_mut(&mut state);
        match command {
            Command::Transport { input, action } => {
                let mut inputs = state.inputs.iter_mut();
                let input = inputs.find(|one| one.id == input).ok_or("unknown")?;
                input.state = match action {
                    Transport::Play => "playing",
                    Transport::Pause => "paused",
                    Transport::Stop => "stopped",
                    Transport::Next | Transport::Previous => input.state,
                };
            }
            Command::Volume { to, volume } => {
                for output in state.outputs.iter_mut().filter(|one| one.id == to) {
                    output.volume = Some(volume);
                }
                for group in state.groups.iter_mut().filter(|one| one.id == to) {
                    group.volume = Some(volume);
                }
            }
            Command::Connect { from, to } => {
                if state.routes.iter().any(|route| route.to == to) {
                    return Err("output_busy");
                }
                let (gain, is_muted) = (0, false);
                state.routes.push(Route {
                    from,
                    to,
                    gain,
                    is_muted,
                });
            }
            Command::Gain { from, to, gain } => {
                let ours = |route: &&mut Route| route.from == from && route.to == to;
                for route in state.routes.iter_mut().filter(ours) {
                    route.gain = gain;
                }
            }
            _ => {}
        }
        self.news.send_modify(|number| *number += 1);
        Ok(())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [port, address, feedback_port, access] = &args[..] else {
        return Err("see the first lines of this file".into());
    };
    let sender = Sender {
        address: address.parse()?,
        access: match access.as_str() {
            "view" => Access::View,
            "control" => Access::Control,
            _ => return Err("view or control".into()),
        },
        feedback_port: feedback_port.parse()?,
        with_titles: true,
    };
    let output = |id: &str, name: &str| Output {
        id: id.into(),
        name: name.into(),
        is_available: true,
        volume: Some(0.25),
    };
    let state = State {
        inputs: vec![Input {
            id: "player".into(),
            name: "Player".into(),
            state: "stopped",
            is_player: true,
            title: Some("K\u{fc}chenlied".into()),
        }],
        outputs: vec![output("bath", "Bath"), output("kitchen", "Kitchen")],
        groups: vec![Group {
            id: "house".into(),
            name: "House".into(),
            volume: Some(0.5),
        }],
        routes: Vec::new(),
    };
    let (news, heard) = watch::channel(0);
    let house = Arc::new(House {
        state: Mutex::new(Arc::new(state)),
        news,
    });
    let server = Server::bind(port.parse()?, vec![sender])?;
    println!("listening at {}", server.port()?);
    server.run(house, heard).await;
    Ok(())
}
