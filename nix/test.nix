# NixOS VM test: the module starts the service behind nginx, and the security behaviour holds.
# Run with `nix flake check` (needs KVM).
self:
{
  name = "pairdrop-rs";

  nodes.machine =
    { ... }:
    {
      imports = [ self.nixosModules.default ];

      services.pairdrop-rs = {
        enable = true;
        trustedProxyHops = 1;
      };

      services.nginx = {
        enable = true;
        recommendedProxySettings = true;
        virtualHosts."drop.test".locations."/" = {
          proxyPass = "http://127.0.0.1:3000";
          proxyWebsockets = true;
        };
      };
      networking.hosts."127.0.0.1" = [ "drop.test" ];
    };

  testScript = ''
    machine.wait_for_unit("pairdrop-rs.service")
    machine.wait_for_unit("nginx.service")
    machine.wait_for_open_port(3000)

    # Only on loopback.
    machine.fail("ss -tln | grep -q '0.0.0.0:3000'")

    # Client and headers through the proxy.
    machine.succeed("curl -sf http://drop.test/ | grep -q '<title>'")
    machine.succeed("curl -sfI http://drop.test/ | grep -qi 'require-trusted-types-for'")
    machine.succeed("curl -sf http://drop.test/config | grep -q signalingServer")

    ws = (
        "curl -s -o /dev/null -m 2 -w '%{http_code}' "
        "-H 'Connection: Upgrade' -H 'Upgrade: websocket' -H 'Sec-WebSocket-Version: 13' "
        "-H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' "
    )
    # Our own page may connect; another site's page may not.
    assert machine.succeed(ws + "-H 'Origin: http://drop.test' http://drop.test/server || true") == "101"
    assert machine.succeed(ws + "-H 'Origin: https://evil.test' http://drop.test/server || true") == "403"
  '';
}
