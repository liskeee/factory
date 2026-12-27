mod base64_text;
mod channel;
mod instance;
mod machine;
mod messages;
mod program;
mod schema;
mod services;
mod state;

pub use channel::{
    ChannelError, bind_private, connect, connect_for_work, gone, greet, greet_for_work,
    hosting_token, is_identity, log, login_token, peer_version, receive_message, receive_order,
    receive_request, send_message, serving_process, unserved, write_lines, write_message,
};
pub use instance::Instance;
pub use machine::*;
pub use messages::*;
pub use program::{end_asked, end_signal, idle, refuse_replaced, serve_each, take_lock};
pub use schema::{CLIENT, Contract, MACHINE, Message};
pub use services::{Service, not_installed, systemctl};
pub use state::{
    EXECUTOR_DRAINING, EXECUTOR_STOPPED, end_stop_intent, harness_program, harness_program_file,
    keep_stop_intent, no_new_work, state_unwritable, stopped_by_owner,
};
