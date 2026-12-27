//! What an agent can ask for a server: whether it takes containers, and, once
//! a person approved it, that its containers go elsewhere. A server is let in
//! by a person alone.

use havn_ui_contract::data::nodes::{self, Cmd};

use super::super::answer::Reply;
use super::super::args::{Kind, Param};
use super::{Call, Effect, REASON, Run, Tool};

const SERVER: Param = Param::needed(
    "server",
    Kind::Text,
    "The server's name, as list_servers gives it.",
);

pub(super) const CLOSE: Tool = Tool {
    name: "close_server",
    title: "Close a server for new containers",
    says: "Places no new containers on a server. What runs there keeps running. open_server undoes it.",
    params: &[SERVER],
    effect: Effect::Changes,
    run: Run::AtOnce(|call| call.order(Cmd::Close { node: server(call) }, "Closed.")),
};

pub(super) const OPEN: Tool = Tool {
    name: "open_server",
    title: "Open a server for new containers",
    says: "Places containers on a server again that was closed. If it is being emptied, that ends.",
    params: &[SERVER],
    effect: Effect::Changes,
    run: Run::AtOnce(|call| call.order(Cmd::Open { node: server(call) }, "Opened.")),
};

pub(super) const EMPTY: Tool = Tool {
    name: "empty_server",
    title: "Move containers off a server",
    says: "Moves the containers of a server to the others, a few at a time: each stops once its replacement runs. Databases, and apps with volumes, stay. list_servers says how far it is. Waits for a person to approve it.",
    params: &[SERVER, REASON],
    effect: Effect::Interrupts,
    run: Run::AtOnce(|call| ask(call, Cmd::Empty { node: server(call) })),
};

pub(super) const REMOVE: Tool = Tool {
    name: "remove_server",
    title: "Remove a server",
    says: "Takes a server out, after moving its containers to the others where there is room. Its databases stop and its volumes are out of reach, with their data on its disks. Images Havn built that only it has are gone. Waits for a person to approve it.",
    params: &[SERVER, REASON],
    effect: Effect::Interrupts,
    run: Run::AtOnce(|call| ask(call, Cmd::Remove { node: server(call) })),
};

pub(super) const GIVE_UP: Tool = Tool {
    name: "give_up_on_server",
    title: "Start what a silent server ran elsewhere",
    says: "Starts the containers of a server that does not report on the other servers. If it is alive after all, two copies of each run until it reports again and the new ones are known to work. Runs and commands that were under way there count as lost. Waits for a person to approve it.",
    params: &[SERVER, REASON],
    effect: Effect::Interrupts,
    run: Run::AtOnce(|call| ask(call, Cmd::GiveUpOn { node: server(call) })),
};

fn server(call: &Call<'_>) -> String {
    call.args.text(SERVER.name).to_owned()
}

fn ask(call: &Call<'_>, command: Cmd) -> Reply {
    call.ask_if(command.clone(), |data| {
        nodes::check(data, &command).map_err(|refusal| refusal.message)
    })
}
