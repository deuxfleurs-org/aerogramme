use aero_user::login::ArcLoginProvider;
use anyhow::{anyhow, bail, Context, Result};
use imap_codec::imap_types::{
    command::{Command, CommandBody},
    core::Tag,
    response::{Code, Status},
};

use crate::imap::capability::{ClientCapability, ServerCapability};
use crate::imap::command::{anonymous, authenticated, selected};
use crate::imap::flow;
use crate::imap::request::Request;
use crate::imap::response::{Body, Response, ResponseOrIdle, SyncError};

//----- Observability
use prometheus::{register_int_counter, register_int_gauge, IntCounter, IntGauge};

lazy_static::lazy_static! {
    pub static ref INSTANCES_CREATED: IntCounter = register_int_counter!(
        "imap_instances_created_total",
        "Number of created IMAP sessions since server run",
    ).unwrap();

    pub static ref INSTANCES_CURRENT: IntGauge = register_int_gauge!(
        "imap_instances_current",
        "Number of current IMAP active sessions",
    ).unwrap();
}

//-----

pub struct Instance {
    pub login_provider: ArcLoginProvider,
    pub server_capabilities: ServerCapability,
    pub client_capabilities: ClientCapability,
    pub state: flow::State,
}
impl Instance {
    pub fn new(login_provider: ArcLoginProvider, cap: ServerCapability) -> Self {
        o11y::INSTANCES_CREATED.inc();
        o11y::INSTANCES_CURRENT.inc();
        let client_cap = ClientCapability::new(&cap);
        Self {
            login_provider,
            state: flow::State::NotAuthenticated,
            server_capabilities: cap,
            client_capabilities: client_cap,
        }
    }

    pub async fn request(&mut self, req: Request) -> ResponseOrIdle {
        match req {
            Request::IdleStart(tag) => self.idle_init(tag),
            Request::IdlePoll => self.idle_poll().await,
            Request::ImapCommand(cmd) => {
                let witness = o11y::CmdWitness::new(&cmd);
                let ret = self.command(cmd).await;
                witness.observe();
                ret
            }
        }
    }

    fn idle_init(&mut self, tag: Tag<'static>) -> ResponseOrIdle {
        // Build transition
        //@FIXME the notifier should be hidden inside the state and thus not part of the transition!
        let transition = flow::Transition::Idle(tag.clone(), tokio::sync::Notify::new());

        // Try to apply the transition and get the stop notifier
        let maybe_stop = self
            .state
            .apply(transition)
            .context("IDLE transition failed")
            .and_then(|_| {
                self.state
                    .notify()
                    .ok_or(anyhow!("IDLE state has no Notify object"))
            });

        // Build an appropriate response
        match maybe_stop {
            Ok(stop) => ResponseOrIdle::IdleAccept(stop),
            Err(e) => {
                tracing::error!(err=?e, "unable to init idle due to a transition error");
                //ResponseOrIdle::IdleReject(tag)
                let no = Response::build()
                    .tag(tag)
                    .message(
                        "Internal error, processing command triggered an illegal IMAP state transition",
                    )
                    .no()
                    .unwrap();
                ResponseOrIdle::IdleReject(no)
            }
        }
    }

    async fn idle_poll(&mut self) -> ResponseOrIdle {
        match self.idle_poll_happy().await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(err=?e, "something bad happened in idle");
                self.state
                    .apply(flow::Transition::Logout { needs_bye: true })
                    .unwrap();
                ResponseOrIdle::Response(
                    Response::build()
                        .message("error during idle")
                        .bad()
                        .unwrap(),
                )
            }
        }
    }

    async fn idle_poll_happy(&mut self) -> Result<ResponseOrIdle> {
        let (mbx, tag, stop) = match &mut self.state {
            flow::State::Idle(_, ref mut mbx, _, tag, stop) => (mbx, tag.clone(), stop.clone()),
            _ => bail!("Invalid session state, can't idle"),
        };

        tokio::select! {
            _ = stop.notified() => {
                self.state.apply(flow::Transition::UnIdle)?;
                return Ok(ResponseOrIdle::Response(Response::build()
                    .tag(tag.clone())
                    .message("IDLE completed")
                    .ok()?))
            },
            change = mbx.idle_sync() => {
                tracing::debug!("idle event");
                return Ok(ResponseOrIdle::IdleEvent(change?));
            }
        }
    }

    async fn command(&mut self, cmd: Command<'static>) -> ResponseOrIdle {
        // Command behavior is modulated by the state.
        // To prevent state error, we handle the same command in separate code paths.
        let (resp, tr) = match &mut self.state {
            flow::State::NotAuthenticated => {
                let ctx = anonymous::AnonymousContext {
                    req: &cmd,
                    login_provider: &self.login_provider,
                    server_capabilities: &self.server_capabilities,
                };
                anonymous::dispatch(ctx).await
            }
            flow::State::Authenticated(ref user) => {
                let ctx = authenticated::AuthenticatedContext {
                    req: &cmd,
                    server_capabilities: &self.server_capabilities,
                    client_capabilities: &mut self.client_capabilities,
                    user,
                };
                authenticated::dispatch(ctx).await
            }
            flow::State::Selected(ref user, ref mut mailbox, ref perm) => {
                let ctx = selected::SelectedContext {
                    req: &cmd,
                    server_capabilities: &self.server_capabilities,
                    client_capabilities: &mut self.client_capabilities,
                    user,
                    mailbox,
                    perm,
                };
                selected::dispatch(ctx).await
            }
            flow::State::Idle(..) => Err(anyhow!("can not receive command while idling")),
            flow::State::Logout { .. } => Response::build()
                .tag(cmd.tag.clone())
                .message("No commands are allowed in the LOGOUT state.")
                .bad()
                .map(|r| (r, flow::Transition::None)),
        }
        .unwrap_or_else(|err| {
            if let Some(e) = err.downcast_ref::<SyncError>() {
                tracing::debug!("command raised SyncError {e}, disconnecting client");
                match e {
                    SyncError::UidvalidityChanged(uidv) => (
                        Response::build()
                            .to_req(&cmd)
                            .message("Command rejected because UIDVALIDITY changed")
                            .set_body(vec![Body::Status(
                                Status::ok(
                                    None,
                                    Some(Code::UidValidity(*uidv)),
                                    "New UIDVALIDITY value!",
                                )
                                .unwrap(),
                            )])
                            .no()
                            .unwrap(),
                        flow::Transition::Logout { needs_bye: true },
                    ),
                    SyncError::MailboxDeleted => (
                        Response::build()
                            .to_req(&cmd)
                            .message("Selected mailbox has been deleted")
                            .no()
                            .unwrap(),
                        flow::Transition::Logout { needs_bye: true },
                    ),
                }
            } else {
                tracing::error!("Command error {:?} occured while processing {:?}", err, cmd);
                (
                    Response::build()
                        .to_req(&cmd)
                        .message("Internal error while processing command")
                        .bad()
                        .unwrap(),
                    flow::Transition::None,
                )
            }
        });

        if let Err(e) = self.state.apply(tr) {
            tracing::error!(
                "Transition error {:?} occured while processing on command {:?}",
                e,
                cmd
            );
            return ResponseOrIdle::Response(Response::build()
                .to_req(&cmd)
                .message(
                    "Internal error, processing command triggered an illegal IMAP state transition",
                )
                .bad()
                .unwrap());
        }

        ResponseOrIdle::Response(resp)

        /*match &self.state {
            flow::State::Idle(_, _, _, _, n) => ResponseOrIdle::StartIdle(n.clone()),
            _ => ResponseOrIdle::Response(resp),
        }*/
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        o11y::INSTANCES_CURRENT.dec();
    }
}

mod o11y {
    //----- Observability
    use super::*;
    use prometheus::*;

    lazy_static::lazy_static! {
        pub static ref INSTANCES_CREATED: IntCounter = register_int_counter!(
            "imap_instances_created_total",
            "Number of created IMAP sessions since server run",
        ).unwrap();

        pub static ref INSTANCES_CURRENT: IntGauge = register_int_gauge!(
            "imap_instances_current",
            "Number of current IMAP active sessions",
        ).unwrap();

        pub static ref IMAP_COMMAND_DURATION: HistogramVec = register_histogram_vec!(
            "imap_command_durations_seconds",
            "IMAP commands duration",
            &[ "cmd" ],
            vec![0.00001, 0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 15.0, 30.0, 60.0, 600.0],
        ).unwrap();
    }

    fn cmd_to_label<'a>(cmd: &Command<'a>) -> &'static str {
        match &cmd.body {
            CommandBody::Capability => "capability",
            CommandBody::Noop => "noop",
            CommandBody::Logout => "logout",
            CommandBody::Authenticate { .. } => "authenticate",
            CommandBody::Login { .. } => "login",
            CommandBody::Select { .. } => "select",
            CommandBody::Unselect => "unselect",
            CommandBody::Examine { .. } => "examine",
            CommandBody::Create { .. } => "create",
            CommandBody::Delete { .. } => "delete",
            CommandBody::Rename { .. } => "rename",
            CommandBody::Subscribe { .. } => "subscribe",
            CommandBody::Unsubscribe { .. } => "unsubscribe",
            CommandBody::List { .. } => "list",
            CommandBody::Lsub { .. } => "lsub",
            CommandBody::Status { .. } => "status",
            CommandBody::Append { .. } => "append",
            CommandBody::Check => "check",
            CommandBody::Close => "close",
            CommandBody::Expunge { .. } => "expunge",
            CommandBody::Search { .. } => "search",
            CommandBody::Fetch { .. } => "fetch",
            CommandBody::Store { .. } => "store",
            CommandBody::Copy { .. } => "copy",
            CommandBody::Idle => "idle",
            CommandBody::Enable { .. } => "enable",
            CommandBody::Compress { .. } => "compress",
            CommandBody::GetQuota { .. } => "get-quota",
            CommandBody::GetQuotaRoot { .. } => "get-quota-root",
            CommandBody::SetQuota { .. } => "set-quota",
            CommandBody::Move { .. } => "move",
        }
    }

    pub(crate) struct CmdWitness {
        timer: HistogramTimer,
    }

    impl CmdWitness {
        pub(crate) fn new(cmd: &Command<'_>) -> Self {
            let label_value = cmd_to_label(cmd);
            let metric = IMAP_COMMAND_DURATION.with_label_values(&[label_value]);
            Self {
                timer: metric.start_timer(),
            }
        }

        pub(crate) fn observe(self) {
            self.timer.observe_duration();
        }
    }
}
