{
  description = "libs: shared audio libraries and the base development shell";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, flake-utils, rust-overlay }:
    flake-utils.lib.eachDefaultSystem (system:
      let
        pkgs = import nixpkgs {
          inherit system;
          overlays = [ rust-overlay.overlays.default ];
        };
        rust = pkgs.rust-bin.stable.latest.default.override {
          extensions = [ "rust-src" "rust-analyzer" ];
          targets = [ "wasm32-unknown-unknown" ];
        };
        linux = pkgs.stdenv.hostPlatform.isLinux;
        audioLibs = pkgs.lib.optionals linux (with pkgs; [ alsa-lib pipewire jack2 ]);
        # jack2 supplies jack.pc/headers at build time; at run time libjack must
        # come from pipewire-jack so we talk to the PipeWire graph, not a jackd.
        runtimeLibs = pkgs.lib.optionals linux [ pkgs.pipewire.jack pkgs.alsa-lib pkgs.pipewire ];
      in {
        devShells.default = pkgs.mkShell ({
          nativeBuildInputs = with pkgs; [
            rust cargo-nextest cargo-deny pkg-config just
            nodejs pnpm ffmpeg
          ];
          buildInputs = audioLibs;
          RUST_BACKTRACE = "1";
        } // pkgs.lib.optionalAttrs linux {
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
          # Nix's ALSA doesn't know about the host's PipeWire routing. Reuse the
          # host config and point at Nix's PipeWire ALSA plugin so `default` works.
          ALSA_CONFIG_PATH = "/usr/share/alsa/alsa.conf";
          ALSA_PLUGIN_DIR = "${pkgs.pipewire}/lib/alsa-lib";
        });
      });
}
