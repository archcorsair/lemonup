{
  lib,
  stdenv,
  rustPlatform,
  installShellFiles,
  pkg-config,
  sqlite,
}:

let
  cargoToml = lib.importTOML ../Cargo.toml;
in
rustPlatform.buildRustPackage {
  pname = "lemonup";
  inherit (cargoToml.workspace.package) version;

  # Only the files the build reads, so docs changes don't trigger a rebuild.
  src = lib.fileset.toSource {
    root = ./..;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  # The nixpkgs Rust hooks turn off the bundled SQLite of rusqlite and link
  # the system one through pkg-config.
  nativeBuildInputs = [
    installShellFiles
    pkg-config
  ];
  buildInputs = [ sqlite ];

  cargoBuildFlags = [
    "-p"
    "lemonup-app"
    "--bin"
    "lemonup"
  ];

  # Run the tests of every crate in the workspace.
  doCheck = true;
  cargoTestFlags = [ "--workspace" ];

  # Some tests look up the home directory, and the build sandbox has none.
  preCheck = ''
    export HOME="$TMPDIR"
  '';

  # The HTTP client tests start a server on 127.0.0.1.
  __darwinAllowLocalNetworking = true;

  postInstall = lib.optionalString (stdenv.buildPlatform.canExecute stdenv.hostPlatform) ''
    installShellCompletion --cmd lemonup \
      --bash <($out/bin/lemonup completions bash) \
      --fish <($out/bin/lemonup completions fish) \
      --zsh <($out/bin/lemonup completions zsh)
    mkdir -p $out/share/nushell/vendor/autoload
    $out/bin/lemonup completions nushell > $out/share/nushell/vendor/autoload/lemonup.nu
  '';

  meta = {
    description = "Terminal addon manager for World of Warcraft";
    homepage = "https://lemonup.org";
    license = lib.licenses.mit;
    mainProgram = "lemonup";
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
  };
}
