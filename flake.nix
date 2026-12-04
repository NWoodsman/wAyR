{
  description = "wAyR — a 3D spatial Wayland compositor (smithay + OpenGL ES)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, flake-utils, rust-overlay }:
    flake-utils.lib.eachSystem [ "x86_64-linux" "aarch64-linux" ] (system:
      let
        pkgs = import nixpkgs {
          inherit system;
          overlays = [ (import rust-overlay) ];
        };

        # Toolchain pinned by ./rust-toolchain.toml
        rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

        # Native libraries smithay links against or dlopen()s at runtime.
        runtimeLibs = with pkgs; [
          # Wayland / input
          wayland
          libxkbcommon
          libinput
          udev
          seatd # libseat

          # DRM / KMS / GBM / EGL / GLES
          libdrm
          libgbm
          libglvnd # libEGL / libGLESv2
          pixman
        ];
        rustPlatform = pkgs.makeRustPlatform {
          cargo = rustToolchain;
          rustc = rustToolchain;
        };

        # `nix run github:NWoodsman/wAyR -- --spawn foot`: a release build, wrapped so it
        # finds EGL/GLES (dlopen()ed; the NixOS driver comes from /run/opengl-driver
        # through libglvnd), a cursor theme, and xwayland-satellite (after the user's own
        # PATH) for X11 apps.
        wayr = rustPlatform.buildRustPackage {
          pname = "wayr";
          version = "0.1.0";
          src = pkgs.lib.cleanSource ./.;
          cargoLock.lockFile = ./Cargo.lock;
          nativeBuildInputs = [ pkgs.pkg-config pkgs.makeWrapper rustPlatform.bindgenHook ];
          buildInputs = runtimeLibs;
          doCheck = false;
          postInstall = ''
            install -Dm644 data/wayr-portals.conf $out/share/xdg-desktop-portal/wayr-portals.conf
          '';
          postFixup = ''
            wrapProgram $out/bin/wayr \
              --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath runtimeLibs} \
              --suffix XCURSOR_PATH : ${pkgs.adwaita-icon-theme}/share/icons \
              --set-default XCURSOR_THEME Adwaita \
              --set-default XCURSOR_SIZE 24 \
              --suffix PATH : ${pkgs.lib.makeBinPath [ pkgs.xwayland-satellite pkgs.xwayland ]}
          '';
          meta.mainProgram = "wayr";
        };
      in
      {
        packages.default = wayr;
        packages.wayr = wayr;

        devShells.default = pkgs.mkShell {
          name = "wayr-dev";

          nativeBuildInputs = with pkgs; [
            rustToolchain
            pkg-config
            clang
            mold

            # Dev tooling
            cargo-watch
            cargo-nextest
            wayland-utils # wayland-info
            wlr-randr
            weston # weston-terminal etc. as test clients
            foot # lightweight test client
            waybar # HUD test client
            rofi # Alt+Enter launcher (Wayland-native since 2.0)
            wev # inspect input reaching clients
            renderdoc
            apitrace # GL call capture
            tracy # frame profiler (tracing-tracy)
            glslang # glslangValidator for GLSL ES shaders
            drm_info # planes / formats / modifiers for scanout debugging
            mesa-demos # eglinfo / es2gears
            openssl # TLS cert for scripts/dev-remote.sh (weston RDP)
            adwaita-icon-theme # xcursor theme for the compositor-drawn cursor
            xwayland-satellite # X11 apps ([xwayland])
          ];

          buildInputs = runtimeLibs;

          # smithay dlopen()s EGL/GLES and wayland-client; make them findable.
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;

          LIBCLANG_PATH = "${pkgs.libclang.lib}/lib";
          RUST_SRC_PATH = "${rustToolchain}/lib/rustlib/src/rust/library";
          RUST_BACKTRACE = "1";

          shellHook = ''
            export XCURSOR_PATH="${pkgs.adwaita-icon-theme}/share/icons''${XCURSOR_PATH:+:$XCURSOR_PATH}"
            export XCURSOR_THEME="''${XCURSOR_THEME:-Adwaita}"
            export XCURSOR_SIZE="''${XCURSOR_SIZE:-24}"
            # Default only: don't clobber a RUST_LOG passed in (e.g. through waypipe/ssh).
            export RUST_LOG="''${RUST_LOG:-info}"
            echo "wAyR dev shell — $(rustc --version)"
          '';
        };

        formatter = pkgs.nixpkgs-fmt;
      });
}
