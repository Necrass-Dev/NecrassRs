 -  Added `RelayConfig`, `Builder::relay_connection`,
    `Builder::relay_connections`, and `codegen::generate_with_relay` to
    opt conforming Relay `*Connection` types into mapping to
    `necrassrs::relay::Connection<Node>` with build-time shape validation.
    [[#155]]
