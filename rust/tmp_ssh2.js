const fs = require('fs');
const p = 'C:/Users/dev/Documents/code/trzsz-ssh/rust/src/ssh.rs';
let s = fs.readFileSync(p, 'utf8');

// 1) The handler carries the `-R` registry so server-opened channels find their
//    local target.
s = s.replace(
  'pub struct ClientHandler {\n    host: String,\n    port: u16,\n    policy: HostKeyPolicy,\n}',
  `pub struct ClientHandler {
    host: String,
    port: u16,
    policy: HostKeyPolicy,
    /// Targets for the `-R` forwards, keyed by what the server bound.
    remote_forwards: Arc<crate::forward::RemoteForwards>,
}`,
);

// 2) Answer the channels the server opens for `-R`.
s = s.replace(
  'impl client::Handler for ClientHandler {\n    type Error = anyhow::Error;\n',
  `impl client::Handler for ClientHandler {
    type Error = anyhow::Error;

    /// A connection arrived on a remote forward: dial the local target and pump.
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        let port = u16::try_from(connected_port).unwrap_or(0);
        let Some((host, host_port)) = self.remote_forwards.lookup(connected_address, port) else {
            eprintln!(
                "tssh: no forward for the server's {connected_address}:{connected_port}"
            );
            let _ = channel.close().await;
            return Ok(());
        };
        tokio::spawn(async move {
            match tokio::net::TcpStream::connect((host.as_str(), host_port)).await {
                Ok(socket) => crate::forward::pump(channel, socket).await,
                Err(err) => {
                    eprintln!("tssh: remote forward cannot reach {host}:{host_port}: {err}");
                }
            }
        });
        Ok(())
    }
`,
);

// 3) Handlers need the registry.
s = s.replace(
  'fn handler_for(target: &ConnectOptions) -> ClientHandler {\n    ClientHandler {\n        host: target.host.clone(),\n        port: target.port,\n        policy: target.host_key_policy,\n    }',
  'fn handler_for(\n    target: &ConnectOptions,\n    remote_forwards: &Arc<crate::forward::RemoteForwards>,\n) -> ClientHandler {\n    ClientHandler {\n        host: target.host.clone(),\n        port: target.port,\n        policy: target.host_key_policy,\n        remote_forwards: Arc::clone(remote_forwards),\n    }',
);
s = s.replace('handler_for(target),', 'handler_for(target, remote_forwards),');
s = s.replace(
  '        return client::connect_stream(Arc::clone(config), stream, handler_for(target))',
  '        return client::connect_stream(Arc::clone(config), stream, handler_for(target, remote_forwards))',
);
s = s.replace(
  'async fn connect_first(\n    config: &Arc<client::Config>,',
  'async fn connect_first(\n    config: &Arc<client::Config>,',
);
fs.writeFileSync(p, s);
console.log('ssh.rs patched');
