{
  lib,
  rustPlatform,
  makeWrapper,
}:

let
  cargoToml = lib.importTOML ../Cargo.toml;
in
rustPlatform.buildRustPackage {
  pname = "pairdrop-rs";
  inherit (cargoToml.package) version;

  # Only what the build needs, so editing docs or CI does not rebuild.
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../src
      ../public
    ];
  };

  # Dependencies are fetched by the hashes in Cargo.lock; no vendor hash to keep up to date.
  cargoLock.lockFile = ../Cargo.lock;

  nativeBuildInputs = [ makeWrapper ];

  # The binary serves the web client from PUBLIC_DIR, which defaults to ./public.
  postInstall = ''
    mkdir -p $out/share/pairdrop-rs
    cp -r public $out/share/pairdrop-rs/public
    wrapProgram $out/bin/pairdrop-rs \
      --set-default PUBLIC_DIR $out/share/pairdrop-rs/public
  '';

  meta = {
    description = "Local file sharing in the browser, with a Rust signaling server";
    homepage = "https://github.com/daviddesmet/pairdrop-rs";
    license = lib.licenses.gpl3Plus;
    mainProgram = "pairdrop-rs";
    platforms = lib.platforms.linux;
  };
}
