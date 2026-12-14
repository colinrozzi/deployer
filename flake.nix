{
  description = "deployer: ships a merge to main onto a host's children, through root's deploy (README.md)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
    rust-overlay = { url = "github:oxalica/rust-overlay"; inputs.nixpkgs.follows = "nixpkgs"; };
    # the theater the tests run against: server2's (host's flake.lock), pinned with its narHash
    theater.url = "github:colinrozzi/theater/bc9ebc9a62ce8a1668f5f919a4c7b36f1946952c";
    # the root the tests deploy through: one with `deploy` (root 0.6.0, experiment 0354)
    root.url = "github:colinrozzi/root/6e05f412553d361530f0ea5dabcc945984f6fde6";
  };

  outputs = { self, nixpkgs, crane, rust-overlay, theater, root, ... }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default ]; };
      craneLib = (crane.mkLib pkgs).overrideToolchain
        (p: p.rust-bin.stable.latest.default.override { targets = [ "wasm32-unknown-unknown" ]; });
      wasm = src: name: extra: craneLib.buildPackage ({
        inherit src;
        strictDeps = true;
        doCheck = false;
        CARGO_BUILD_TARGET = "wasm32-unknown-unknown";
        installPhaseCommand = ''
          mkdir -p $out
          cp target/wasm32-unknown-unknown/release/*.wasm $out/${name}
        '';
      } // extra);
      # the actor, from its cargo sources only (not .github or test-child/), so its store path
      # changes only with its code
      deployerWasm = wasm
        (pkgs.lib.cleanSourceWith {
          src = craneLib.cleanCargoSource ./.;
          filter = path: type: !(builtins.elem (builtins.baseNameOf path) [ ".github" "test-child" ]);
        })
        "deployer.wasm" { };
      # test.sh's children: one crate, a build per mode, so each is different bytes
      child = mode: wasm (craneLib.cleanCargoSource ./test-child) "child-${mode}.wasm" {
        pname = "deployer-test-child-${mode}";
        CHILD_MODE = mode;
      };
      children = pkgs.symlinkJoin {
        name = "deployer-test-children";
        paths = map child [ "stay-0" "stay-1" "exit-2" "stay-3" "exit-4" "stay-5" ];
      };
      # what a host installs: the wasm and its sha256
      deployer = pkgs.runCommand "deployer" { } ''
        mkdir -p $out
        cp ${deployerWasm}/deployer.wasm $out/deployer.wasm
        (cd $out && sha256sum deployer.wasm > deployer.wasm.sha256)
      '';
    in
    {
      packages.${system} = {
        inherit deployer;
        default = deployer;
        # the bare build, for a host that installs the wasm itself (as root's root-wasm)
        deployer-wasm = deployerWasm;
      };

      # the deployer as root's child, under plain `theater spawn`, against a fake GitHub on
      # loopback: a deploy, a bad build rolled back, no downgrade, restore after a restart, held
      checks.${system}.default = pkgs.runCommand "deployer-test"
        { nativeBuildInputs = with pkgs; [ bash coreutils gnused gnugrep openssl python3 ]; } ''
        export HOME=$TMPDIR
        bash ${./test.sh} ${theater.packages.${system}.theater}/bin/theater ${root.packages.${system}.root}/root.wasm \
          ${deployer}/deployer.wasm ${children} ${root.packages.${system}.client}/bin/root
        touch $out
      '';
    };
}
