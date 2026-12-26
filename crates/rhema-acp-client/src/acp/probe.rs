//! A manual probe of the SDK's subprocess transport against the
//! real binary: `cargo test probe_subprocess -- --ignored`
//! (RHEMA_DESKTOP_ACP_COMMAND set).

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v2::schema::{
    Implementation, InitializeRequest, InitializeResponse, RequestPermissionRequest,
    RequestPermissionResponse, UpdateSessionNotification,
};
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Client};
use anyhow::Result;

use super::connection::permission_outcome;

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn probe_subprocess() {
    let command = std::env::var("RHEMA_DESKTOP_ACP_COMMAND").unwrap_or_else(|_| "rhema".to_owned());
    let config = AcpAgentConfig::new(command.clone()).args(["acp", "--protocol", "v2"]);
    let agent = AcpAgent::new(config);
    let started = std::time::Instant::now();
    let result: Result<(), agent_client_protocol::Error> = Client
        .v2()
        .on_receive_notification(
            async |_notification: UpdateSessionNotification, _cx| Ok(()),
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async |request: RequestPermissionRequest, responder, _cx| {
                let _ = responder.respond(RequestPermissionResponse::new(permission_outcome(
                    &request, true,
                )));
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent, async move |cx| {
            let _: InitializeResponse = cx
                .send_request(InitializeRequest::new(
                    ProtocolVersion::V2,
                    Implementation::new("probe", "0.0.0"),
                ))
                .block_task()
                .await?;
            eprintln!("probe: initialize answered in {:?}", started.elapsed());
            Ok(())
        })
        .await;
    eprintln!(
        "probe: connect_with returned {result:?} after {:?}",
        started.elapsed()
    );
}
