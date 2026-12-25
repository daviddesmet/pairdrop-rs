# Deployment Notes

## TURN server for Internet Transfer

Beware that you have to host your own TURN server to enable transfers between different networks.

Follow [this guide](https://gabrieltanner.org/blog/turn-server/) to either install coturn directly on your system (Step 1) 
or deploy it via Docker (Step 5).

You can use the `compose.coturn.yml` in this repository. See [Coturn and PairDrop via Docker Compose](#coturn-and-pairdrop-via-docker-compose).
 
Alternatively, use a free, pre-configured TURN server like [OpenRelay](https://www.metered.ca/tools/openrelay/)

<br>

## PairDrop via HTTPS

On some browsers PairDrop must be served over TLS in order for some features to work properly.
These may include:
- Copying an incoming message via the 'copy' button
- Installing PairDrop as PWA
- Persistent pairing of devices
- Changing of the display name
- Notifications

Naturally, this is also recommended to increase security.

Behind a reverse proxy, set `TRUSTED_PROXY_HOPS` to the number of proxies (usually `1`) and let the
proxy append the client address, e.g. for nginx:

```nginx
location / {
    proxy_pass http://127.0.0.1:3000;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
}
```

Keep the server itself reachable only through the proxy (bind it to loopback): a client that can
connect directly could write its own `X-Forwarded-For` and choose its IP room.

<br>

## Deployment with Docker

The easiest way to get PairDrop up and running is by using Docker.

### Docker Image from Docker Hub

```bash
docker run -d --restart=unless-stopped --name=pairdrop -p 127.0.0.1:3000:3000 lscr.io/linuxserver/pairdrop
```
> This image is hosted by [linuxserver.io](https://linuxserver.io). For more information visit https://hub.docker.com/r/linuxserver/pairdrop


<br>

### Docker Image from GitHub Container Registry (ghcr.io)

```bash
docker run -d --restart=unless-stopped --name=pairdrop -p 127.0.0.1:3000:3000 ghcr.io/schlagmichdoch/pairdrop
```


<br>

### Docker Image self-built

#### Build the image

```bash
docker build --pull . -f Dockerfile -t pairdrop
```

> A GitHub action is set up to do this step automatically at the release of new versions.
>
> `--pull` ensures always the latest node image is used.

#### Run the image

```bash
docker run -d --restart=unless-stopped --name=pairdrop -p 127.0.0.1:3000:3000 -it pairdrop
```

> You must use a server proxy to set the `X-Forwarded-For` header 
> to prevent all clients from discovering each other (See [#HTTP-Server](#http-server)).
>
> To prevent bypassing the proxy by reaching the docker container directly, 
> `127.0.0.1` is specified in the run command.


<br>

### Flags

Set options by using the following flags in the `docker run` command:

#### Port

```bash
-p 127.0.0.1:8080:3000
```

> Specify the port used by the docker image
>
> - 3000 -> `-p 127.0.0.1:3000:3000`
> - 8080 -> `-p 127.0.0.1:8080:3000`

#### Set Environment Variables via Docker

Environment Variables are set directly in the `docker run` command: \
e.g. `docker run -p 127.0.0.1:3000:3000 -it pairdrop -e DEBUG_MODE="true"`

Overview of available Environment Variables are found [here](#environment-variables).

Example:
```bash
docker run -d \
    --name=pairdrop \
    --restart=unless-stopped \
    -p 127.0.0.1:3000:3000 \
    -e PUID=1000 \
    -e PGID=1000 \
    -e WS_SERVER=false \
    -e WS_FALLBACK=false \
    -e RTC_CONFIG=false \
    -e RATE_LIMIT=false \
    -e DEBUG_MODE=false \
    -e TZ=Etc/UTC \
    lscr.io/linuxserver/pairdrop 
```

<br>

## Deployment with Docker Compose

Here's an example docker compose file:

```yaml
version: "3"
services:
    pairdrop:
        image: "lscr.io/linuxserver/pairdrop:latest"
        container_name: pairdrop
        restart: unless-stopped
        environment:
            - PUID=1000 # UID to run the application as
            - PGID=1000 # GID to run the application as
            - WS_FALLBACK=false # Set to true to enable websocket fallback if the peer to peer WebRTC connection is not available to the client.
            - RATE_LIMIT=false # Set to true to limit clients to 1000 requests per 5 min.
            - RTC_CONFIG=false # Set to the path of a file that specifies the STUN/TURN servers.
            - DEBUG_MODE=false # Set to true to debug container and peer connections.
            - TZ=Etc/UTC # Time Zone
        ports:
            - "127.0.0.1:3000:3000" # Web UI
```

Run the compose file with `docker compose up -d`.

> You must use a server proxy to set the `X-Forwarded-For` header
> to prevent all clients from discovering each other (See [#HTTP-Server](#http-server)).
>
> To prevent bypassing the proxy by reaching the Docker container 
> directly, `127.0.0.1` is specified in the `ports` argument.

<br>

## Deployment on NixOS

The repository is a flake with a package and a NixOS module.

```nix
# flake.nix of your system
inputs.pairdrop-rs = {
  url = "github:daviddesmet/pairdrop-rs";
  inputs.nixpkgs.follows = "nixpkgs";
};

# ... and add inputs.pairdrop-rs.nixosModules.default to your system's modules.
```

```nix
# configuration.nix
services.pairdrop-rs = {
  enable = true;
  trustedProxyHops = 1;
};

services.nginx = {
  enable = true;
  recommendedProxySettings = true; # passes Host and X-Forwarded-For on
  virtualHosts."drop.example.com" = {
    enableACME = true;
    forceSSL = true;
    locations."/" = {
      proxyPass = "http://127.0.0.1:3000";
      proxyWebsockets = true;
    };
  };
};
```

The service listens on loopback only by default and runs sandboxed without a persistent user. All
options are in [`nix/module.nix`](../nix/module.nix). Update with `nix flake update pairdrop-rs`.

<br>

## Deployment from source

Clone this repository and enter the folder

```bash
git clone https://github.com/daviddesmet/pairdrop-rs.git && cd pairdrop-rs
```

Build and start the server with:

```bash
cargo run --release
```

> By default the server listens on port 3000 and serves `public/` from the working directory.
> Set `PUBLIC_DIR` to serve it from somewhere else.

<br>

### Options / Flags

These are only reasonable when running the binary directly rather than the container.

#### Port

```bash
PORT=3000
```

> Default: `3000`
>
> e.g. `PORT=3010 cargo run --release`

#### Local Run

```bash
cargo run --release -- --localhost-only
```

> Only allow connections from localhost.
>
> You must use a server proxy to set the `X-Forwarded-For` header
> to prevent all clients from discovering each other (See [#HTTP-Server](#http-server)).
>
> Use this to prevent clients from bypassing the reverse proxy by reaching the server directly.
> The container does the same thing by publishing its port on `127.0.0.1`.

#### Production (rate-limit, localhost-only)

```bash
RATE_LIMIT=true cargo run --release -- --localhost-only
```

> Upstream's `--auto-restart` has no equivalent here. The server does not respawn itself, because
> a container restart policy or a systemd unit does that job better.

#### Set Environment Variables

Set them in front of the run command. The syntax differs between Unix and Windows.

On Unix based systems

```bash
PORT=3000 RTC_CONFIG="rtc_config.json" cargo run --release
```

On Windows

```powershell
$env:PORT=3000; $env:RTC_CONFIG="rtc_config.json"; cargo run --release
```

Overview of available Environment Variables are found [here](#environment-variables).

<br>

## Environment Variables

Everything this server reads, in one place. Each one has a section below.

| Variable | Default | Meaning |
| --- | --- | --- |
| `PORT` | `3000` | Port to listen on. |
| `PUBLIC_DIR` | `public` | Directory the client is served from, relative to the working directory. |
| `DEBUG_MODE` | `false` | Log peer IP details and expose `/ip`. Never use in production. |
| `RATE_LIMIT` | `false` | `true` limits each client to 1000 requests per 5 minutes. |
| `WS_FALLBACK` | `false` | Relay transfers through the server when WebRTC is unavailable. |
| `RTC_CONFIG` | `false` | Path to a JSON file specifying STUN/TURN servers. |
| `SIGNALING_SERVER` | `false` | Use another instance's signaling server, as a host without a protocol prefix. |
| `IPV6_LOCALIZE` | `false` | `1`-`7`: how many IPv6 hextets group peers into a room. `4` groups a `/64`. |
| `TRUSTED_PROXY_HOPS` | `0` | Number of reverse proxies in front of the server, usually `1`. They must connect from a local or private address. With `0`, connections through a proxy are refused. **Added by this fork.** |
| `ALLOWED_ORIGINS` | unset | Comma-separated origins (e.g. `https://drop.example.com`) whose pages may connect besides this server's own. Only needed if the proxy does not pass the `Host` header on, or if another instance uses this one as its `SIGNALING_SERVER`. **Added by this fork.** |
| `TRUST_CF_CONNECTING_IP` | `false` | Honour the `cf-connecting-ip` header. **Added by this fork.** |
| `SKIP_RECEIVE_DIALOGS` | `false` | Accept transfers and download them without the confirmation or file received dialogs. **Added by this fork.** |
| `DONATION_BUTTON_*` | unset | `_ACTIVE`, `_LINK`, `_TITLE`. Hidden unless configured in this fork. |
| `TWITTER_BUTTON_*` | unset | As above. Hidden unless configured in this fork. |
| `MASTODON_BUTTON_*` | unset | As above. |
| `BLUESKY_BUTTON_*` | unset | As above. |
| `CUSTOM_BUTTON_*` | unset | As above. |
| `PRIVACYPOLICY_BUTTON_*` | unset | As above. |
| `RUST_LOG` | `pairdrop_rs=info` | Log filter, e.g. `pairdrop_rs=debug`. |

Command-line flags, when running the binary directly: `--localhost-only`, `--rate-limit`,
`--include-ws-fallback`, and `--healthcheck` (used by the container's `HEALTHCHECK`).

Upstream's `--auto-restart` is not implemented. A container restart policy or a systemd unit
does that job better.

### Trusted Cloudflare header

```bash
TRUST_CF_CONNECTING_IP=false
```

> Default: `false`
>
> PairDrop groups peers into rooms by IP, and upstream reads `cf-connecting-ip` unconditionally,
> so anything that can reach the port can forge it and join an arbitrary room
> ([#510](https://github.com/schlagmichdoch/PairDrop/issues/510)). Set this to `true` only when
> Cloudflare is genuinely the only route in.

### Receive dialogs

```bash
SKIP_RECEIVE_DIALOGS=false
```

> Default: `false`
>
> Set this to `true` and neither receive dialog is shown. Incoming transfers are accepted without
> the confirmation dialog, and files download without the file received dialog. Every peer that
> can reach a device can then send it files unprompted, so enable it only where that is fine.
> Browsers that offer the native share sheet still get the file received dialog, since the share
> button lives there.

### Client directory

```bash
PUBLIC_DIR=public
```

> Default: `public`
>
> Where the client is served from, relative to the working directory. The container sets this
> implicitly by placing the client at `/public`.

### Debug Mode

```bash
DEBUG_MODE="true"
```

> Default: `false`
>
> Logs the used environment variables for debugging.
>
> Prints debugging information about the connecting peers IP addresses.
> 
> This is quite useful to check whether the [#HTTP-Server](#http-server)
> is configured correctly, so the auto-discovery feature works correctly.
> Otherwise, all clients discover each other mutually, independently of their network status.
>
> If this flag is set to `"true"` each peer that connects to the PairDrop server will produce a log to STDOUT like this:
>
> ```
> ----DEBUGGING-PEER-IP-START----
> remoteAddress: ::ffff:172.17.0.1
> x-forwarded-for: 19.117.63.126
> cf-connecting-ip: undefined
> PairDrop uses: 19.117.63.126
> IP is private: false
> if IP is private, '127.0.0.1' is used instead
> ----DEBUGGING-PEER-IP-END----
> ```
>
> If the IP address "PairDrop uses" matches the public IP address of the client device, everything is set up correctly. \
> To find out the public IP address of the client device visit https://whatsmyip.com/.
>
> To preserve your clients' privacy: \
> **Never use this environment variable in production!**


<br>

### Rate limiting requests

```bash
RATE_LIMIT=1
```

> Default: `false`
>
> Limits clients to 1000 requests per 5 min
>
> "If you are behind a proxy/load balancer (usually the case with most hosting services, e.g. Heroku, Bluemix, AWS ELB,
> Render, Nginx, Cloudflare, Akamai, Fastly, Firebase Hosting, Rackspace LB, Riverbed Stingray, etc.), the IP address of
> the request might be the IP of the load balancer/reverse proxy (making the rate limiter effectively a global one and
> blocking all requests once the limit is reached) or undefined."
> (See: https://express-rate-limit.mintlify.app/guides/troubleshooting-proxy-issues)
>
> To find the correct number to use for this setting:
>
> 1. Start PairDrop with `DEBUG_MODE=True` and `RATE_LIMIT=1`
> 2. Make a `get` request to `/ip` of the PairDrop instance (e.g. `https://pairdrop-example.net/ip`)
> 3. Check if the IP address returned in the response matches your public IP address (find out by visiting e.g. https://whatsmyip.com/)
> 4. You have found the correct number if the IP addresses match. If not, then increase `RATE_LIMIT` by one and redo 1. - 4.
>
> e.g. on Render you must use RATE_LIMIT=5


<br>

### IPv6 Localization

```bash
IPV6_LOCALIZE=4
```

> Default: `false`
>
> To enable Peer Auto-Discovery among IPv6 peers, you can specify a reduced number of segments \
> of the client IPv6 address to be evaluated as the peer's IP. \
> This can be especially useful when using Cloudflare as a proxy.
>
> The flag must be set to an **integer** between `1` and `7`. \
> The number represents the number of IPv6 [hextets](https://en.wikipedia.org/wiki/IPv6#Address_representation) \
> to match the client IP against. The most common value would be `4`, \
> which will group peers within the same `/64` subnet.


<br>

### Websocket Fallback (for VPN)

```bash
WS_FALLBACK=true
```

> Default: `false`
>
> Provides PairDrop to clients with an included websocket fallback \
> if the peer to peer WebRTC connection is not available to the client.
>
> This is not used on the official https://pairdrop.net website, 
> but you can activate it on your self-hosted instance.\
> This is especially useful if you connect to your instance via a VPN (as most VPN services block WebRTC completely in 
> order to hide your real IP address). ([Read more here](https://privacysavvy.com/security/safe-browsing/disable-webrtc-chrome-firefox-safari-opera-edge/)).
>
> **Warning:** \
> All traffic sent between devices using this fallback
> is routed through the server and therefor not peer to peer!
> 
> Beware that the traffic routed via this fallback is readable by the server. \
> Only ever use this on instances you can trust.
> 
> Additionally, beware that all traffic using this fallback debits the servers data plan.


<br>

### Specify STUN/TURN Servers

```bash
RTC_CONFIG="rtc_config.json"
```

> Default: `false`
>
> Specify the STUN/TURN servers PairDrop clients use by setting \
> `RTC_CONFIG` to a JSON file including the configuration. \
> You can use `rtc_config_example.json` as a starting point.
>
> To host your own TURN server you can follow this guide: https://gabrieltanner.org/blog/turn-server/
> Alternatively, use a free, pre-configured TURN server like [OpenRelay](<[url](https://www.metered.ca/tools/openrelay/)>)
>
> Default configuration:
>
> ```json
> {
>   "sdpSemantics": "unified-plan",
>   "iceServers": [
>     {
>       "urls": "stun:stun.l.google.com:19302"
>     }
>   ]
> }
> ```

<br>

You can host an instance that uses another signaling server
This can be useful if you don't want to trust the client files that are hosted on another instance but still want to connect to devices that use https://pairdrop.net.

### Specify Signaling Server

```bash
SIGNALING_SERVER="pairdrop.net"
```

> Default: `false`
>
> By default, clients connecting to your instance use the signaling server of your instance to connect to other devices.
> 
> By using `SIGNALING_SERVER`, you can host an instance that uses another signaling server.
> 
> This can be useful if you want to ensure the integrity of the client files and don't want to trust the client files that are hosted on another PairDrop instance but still want to connect to devices that use the other instance.
> E.g. host your own client files under *pairdrop.your-domain.com* but use the official signaling server under *pairdrop.net*
> This way devices connecting to *pairdrop.your-domain.com* and *pairdrop.net* can discover each other.
> 
> Beware that the version of your PairDrop server must be compatible with the version of the signaling server.
>
> `SIGNALING_SERVER` must be a valid url without the protocol prefix. 
> Examples of valid values: `pairdrop.net`, `pairdrop.your-domain.com:3000`, `your-domain.com/pairdrop`

<br>

### Customizable buttons for the _About PairDrop_ page

```bash
DONATION_BUTTON_ACTIVE=true
DONATION_BUTTON_LINK="https://www.buymeacoffee.com/pairdrop"
DONATION_BUTTON_TITLE="Buy me a coffee"
TWITTER_BUTTON_ACTIVE=true
TWITTER_BUTTON_LINK="https://twitter.com/account"
TWITTER_BUTTON_TITLE="Find me on Twitter"
MASTODON_BUTTON_ACTIVE=true
MASTODON_BUTTON_LINK="https://mastodon.social/account"
MASTODON_BUTTON_TITLE="Find me on Mastodon"
BLUESKY_BUTTON_ACTIVE=true
BLUESKY_BUTTON_LINK="https://bsky.app/profile/account"
BLUESKY_BUTTON_TITLE="Find me on Bluesky"
CUSTOM_BUTTON_ACTIVE=true
CUSTOM_BUTTON_LINK="https://your-custom-social-network.net/account"
CUSTOM_BUTTON_TITLE="Find me on this custom social network"
PRIVACYPOLICY_BUTTON_ACTIVE=true
PRIVACYPOLICY_BUTTON_LINK="https://link-to-your-privacy-policy.net"
PRIVACYPOLICY_BUTTON_TITLE="Open our privacy policy"
```

> Default: unset
>
> By default, clients will show the default button configuration: GitHub, BuyMeACoffee, Twitter, and FAQ on GitHub.
> 
> The GitHub and FAQ on GitHub buttons are essential, so they are always shown.
> 
> The other buttons can be customized:
>
> * `*_BUTTON_ACTIVE`: set this to `true` to show a natively hidden button or to `false` to hide a normally shown button
> * `*_BUTTON_LINK`: set this to any URL to overwrite the href attribute of the button
> * `*_BUTTON_TITLE`: set this to overwrite the hover title of the button. This will prevent the title from being translated.

<br>

## Healthcheck

> The Docker Image hosted on `ghcr.io` and the self-built Docker Image include a healthcheck.
>
> Read more about [Docker Swarm Usage](docker-swarm-usage.md#docker-swarm-usage).

<br>

## HTTP-Server

When running PairDrop, the `X-Forwarded-For` header has to be set by a proxy. \
Otherwise, all clients will be mutually visible.

To check if your setup is configured correctly [use the environment variable `DEBUG_MODE="true"`](#debug-mode).

### Using nginx

#### Allow http and https requests

```
server {
    listen       80;

    expires epoch;

    location / {
        proxy_connect_timeout 300;
        proxy_pass http://127.0.0.1:3000;
        proxy_set_header Connection "upgrade";
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header X-Forwarded-for $remote_addr;
    }
}

server {
    listen       443 ssl http2;
    ssl_certificate /etc/ssl/certs/pairdrop-dev.crt;
    ssl_certificate_key /etc/ssl/certs/pairdrop-dev.key;

    expires epoch;

    location / {
        proxy_connect_timeout 300;
        proxy_pass http://127.0.0.1:3000;
        proxy_set_header Connection "upgrade";
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header X-Forwarded-for $remote_addr;
    }
}
```

#### Automatic http to https redirect:

```
server {
    listen       80;

    expires epoch;

    location / {
        return 301 https://$host:3000$request_uri;
    }
}

server {
    listen       443 ssl http2;
    ssl_certificate /etc/ssl/certs/pairdrop-dev.crt;
    ssl_certificate_key /etc/ssl/certs/pairdrop-dev.key;

    expires epoch;

    location / {
        proxy_connect_timeout 300;
        proxy_pass http://127.0.0.1:3000;
        proxy_set_header Connection "upgrade";
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header X-Forwarded-for $remote_addr;
    }
}
```


<br>

### Using Apache

install modules `proxy`, `proxy_http`, `mod_proxy_wstunnel`

```bash
a2enmod proxy
```

```bash
a2enmod proxy_http
```

<br>

Create a new configuration file under `/etc/apache2/sites-available` (on Debian)

**pairdrop.conf**

#### Allow HTTP and HTTPS requests

```apacheconf
<VirtualHost *:80>
	ProxyPass / http://127.0.0.1:3000/ upgrade=websocket
</VirtualHost>
<VirtualHost *:443>
	ProxyPass / https://127.0.0.1:3000/ upgrade=websocket
</VirtualHost>
```

#### Automatic HTTP to HTTPS redirect:

```apacheconf
<VirtualHost *:80>
	Redirect permanent / https://127.0.0.1:3000/
</VirtualHost>
<VirtualHost *:443>
	ProxyPass / http://127.0.0.1:3000/ upgrade=websocket
</VirtualHost>
```

Activate the new virtual host and reload Apache:

```bash
a2ensite pairdrop
```

```bash
service apache2 reload
```

<br>

## Coturn and PairDrop via Docker Compose

### Setup container
To run coturn and PairDrop at once by using the `compose.coturn.yml` with TURN over TLS enabled
you need to follow these steps:

1. Generate or retrieve certificates for your `<DOMAIN>` (e.g. letsencrypt / certbot)
2. Create `./ssl` folder: `mkdir ssl`
3. Copy your ssl-certificates and the privkey to `./ssl` 
4. Restrict access to `./ssl`: `chown -R nobody:nogroup ./ssl`
5. Create a dh-params file: `openssl dhparam -out ./ssl/dhparams.pem 4096` 
6. Copy `rtc_config_example.json` to `rtc_config.json`
7. Copy `turnserver_example.conf` to `turnserver.conf`
8. Change `<DOMAIN>` in both files to the domain where your PairDrop instance is running 
9. Change `username` and `password` in `turnserver.conf` and `rtc-config.json`
10. To start the container including coturn run: \
  `docker compose -f compose.coturn.yml up -d`

<br>

#### Setup container
To restart the container including coturn run: \
  `docker compose -f compose.coturn.yml restart`

<br>

#### Setup container
To stop the container including coturn run: \
  `docker compose -f compose.coturn.yml stop`

<br>

### Firewall
To run PairDrop including its own coturn-server you need to punch holes in the firewall. These ports must be opened additionally:
- 3478 tcp/udp
- 5349 tcp/udp
- 10000:20000 tcp/udp

<br>

## Local Development

### Install

The server is Rust, the client is plain static files under `public/`. There is no build step for
either:

```bash
git clone https://github.com/daviddesmet/pairdrop-rs.git && cd pairdrop-rs
```
```bash
cargo run
```

Now point your web browser to `http://localhost:3000`.

- `cargo run` serves `public/` directly, so a client change needs only a reload.
- A server change needs a restart.
- `RUST_LOG=pairdrop_rs=debug cargo run` logs peer connections and room membership.
- To compare behaviour against upstream's Node server, restore it from history first:
  `git checkout fb743eb -- server package.json && npm install && PORT=3001 node server/index.js`.

<br>

#### Testing PWA related features

PWAs require the app to be served from a secure context. `http://localhost:3000` already counts
as one, so service workers, installation and WebRTC all work against `cargo run` with no
certificate at all.

Reaching the dev server from another device on your network does need TLS, since those origins
are not `localhost`. Put a reverse proxy in front with a certificate your devices already trust,
and point it at `127.0.0.1:3000`. If you issue your own CA for that, install it in each device's
trust store:

##### Windows
- Make sure to install it to the `Trusted Root Certification Authorities` store.

##### macOS
- Double-click the installed CA certificate in `Keychain Access`,
- expand `Trust`, and select `Always Trust` for SSL.

##### Firefox
Firefox uses its own trust store:
1. Go to `about:preferences#privacy`, scroll to `Security` and `Certificates`, click `View Certificates`
2. Import your `ca.crt` under `Authorities`
3. When prompted, select `Trust this CA to identify websites` and click _OK_.

##### Chrome
- When using Chrome, you need to restart Chrome so it reloads the trust store (`chrome://restart`).
- Additionally, after installing a new cert, you need to clear the Storage (DevTools → Application → Clear storage → Clear site data).

##### Google Chrome
- To skip certificates entirely, open `chrome://flags/#unsafely-treat-insecure-origin-as-secure`
- Enable `Insecure origins treated as secure` and list the origin you reach the dev server on,
  e.g. `http://192.168.1.10:3000`. This is the quickest way to test PWA behaviour from a phone.

[< Back](/README.md)
