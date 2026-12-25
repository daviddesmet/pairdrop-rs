self:
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.pairdrop-rs;
  inherit (lib)
    mkEnableOption
    mkIf
    mkOption
    optionalAttrs
    types
    ;
  flag = b: if b then "true" else "false";
in
{
  options.services.pairdrop-rs = {
    enable = mkEnableOption "pairdrop-rs, local file sharing in the browser";

    package = mkOption {
      type = types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "pairdrop-rs.packages.\${system}.default";
      description = "The pairdrop-rs package to run.";
    };

    port = mkOption {
      type = types.port;
      default = 3000;
      description = "Port to listen on.";
    };

    localhostOnly = mkOption {
      type = types.bool;
      default = true;
      description = ''
        Listen on 127.0.0.1 only, so that the reverse proxy is the only way in. Clients that can
        connect directly could otherwise claim any address in `X-Forwarded-For`.
      '';
    };

    trustedProxyHops = mkOption {
      type = types.ints.between 0 16;
      default = 0;
      example = 1;
      description = ''
        Number of reverse proxies in front of the server, usually 1. With 0, connections that
        arrive through a proxy are refused.
      '';
    };

    allowedOrigins = mkOption {
      type = types.listOf types.str;
      default = [ ];
      example = [ "https://drop.example.com" ];
      description = ''
        Origins whose pages may connect besides this server's own. Only needed if the proxy does
        not pass the Host header on, or if another instance uses this one as its signaling server.
      '';
    };

    wsFallback = mkOption {
      type = types.bool;
      default = false;
      description = "Relay transfers through the server when WebRTC is unavailable.";
    };

    rateLimit = mkOption {
      type = types.bool;
      default = false;
      description = "Limit each client to 1000 HTTP requests per 5 minutes.";
    };

    ipv6Localize = mkOption {
      type = types.nullOr (types.ints.between 1 7);
      default = null;
      example = 4;
      description = "How many IPv6 hextets group peers into one room; 4 groups a /64.";
    };

    skipReceiveDialogs = mkOption {
      type = types.bool;
      default = false;
      description = ''
        Accept and download incoming transfers without the confirmation and file received dialogs.
      '';
    };

    trustCfConnectingIp = mkOption {
      type = types.bool;
      default = false;
      description = "Honour the cf-connecting-ip header. Only when Cloudflare is the sole way in.";
    };

    rtcConfig = mkOption {
      type = types.nullOr (types.attrsOf types.anything);
      default = null;
      example = lib.literalExpression ''
        {
          sdpSemantics = "unified-plan";
          iceServers = [
            { urls = "stun:stun.l.google.com:19302"; }
            { urls = "turn:turn.example.com:3478"; username = "user"; credential = "secret"; }
          ];
        }
      '';
      description = ''
        STUN/TURN configuration handed to the clients. Unset uses Google's public STUN server.
        Note that it ends up world-readable in the Nix store.
      '';
    };

    environment = mkOption {
      type = types.attrsOf types.str;
      default = { };
      example = {
        PRIVACYPOLICY_BUTTON_ACTIVE = "true";
        PRIVACYPOLICY_BUTTON_LINK = "https://example.com/privacy";
      };
      description = "Further environment variables, see docs/host-your-own.md.";
    };
  };

  config = mkIf cfg.enable {
    systemd.services.pairdrop-rs = {
      description = "pairdrop-rs local file sharing";
      wantedBy = [ "multi-user.target" ];
      after = [ "network.target" ];

      environment = {
        PORT = toString cfg.port;
        TRUSTED_PROXY_HOPS = toString cfg.trustedProxyHops;
        WS_FALLBACK = flag cfg.wsFallback;
        RATE_LIMIT = flag cfg.rateLimit;
        SKIP_RECEIVE_DIALOGS = flag cfg.skipReceiveDialogs;
        TRUST_CF_CONNECTING_IP = flag cfg.trustCfConnectingIp;
      }
      // optionalAttrs (cfg.allowedOrigins != [ ]) {
        ALLOWED_ORIGINS = lib.concatStringsSep "," cfg.allowedOrigins;
      }
      // optionalAttrs (cfg.ipv6Localize != null) {
        IPV6_LOCALIZE = toString cfg.ipv6Localize;
      }
      // optionalAttrs (cfg.rtcConfig != null) {
        RTC_CONFIG = toString (pkgs.writeText "pairdrop-rtc-config.json" (builtins.toJSON cfg.rtcConfig));
      }
      // cfg.environment;

      serviceConfig =
        let
          privilegedPort = cfg.port < 1024;
        in
        {
          ExecStart =
            "${lib.getExe cfg.package}" + lib.optionalString cfg.localhostOnly " --localhost-only";
          Restart = "on-failure";

          # It keeps no state, so it needs no user, no writable paths and no privileges.
          DynamicUser = true;
          AmbientCapabilities = lib.optional privilegedPort "CAP_NET_BIND_SERVICE";
          CapabilityBoundingSet = if privilegedPort then [ "CAP_NET_BIND_SERVICE" ] else [ "" ];
          PrivateUsers = !privilegedPort;
          NoNewPrivileges = true;
          ProtectSystem = "strict";
          ProtectHome = true;
          PrivateTmp = true;
          PrivateDevices = true;
          ProtectProc = "invisible";
          ProcSubset = "pid";
          ProtectClock = true;
          ProtectControlGroups = true;
          ProtectHostname = true;
          ProtectKernelLogs = true;
          ProtectKernelModules = true;
          ProtectKernelTunables = true;
          LockPersonality = true;
          MemoryDenyWriteExecute = true;
          RestrictAddressFamilies = [
            "AF_INET"
            "AF_INET6"
          ];
          RestrictNamespaces = true;
          RestrictRealtime = true;
          RestrictSUIDSGID = true;
          SystemCallArchitectures = "native";
          SystemCallFilter = [
            "@system-service"
            "~@privileged"
            "~@resources"
          ];
          UMask = "0077";
        };
    };
  };
}
