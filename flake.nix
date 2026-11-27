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

          # winit nested inside an X11 host session (unused on Wayland hosts)
          libx11
          libxcursor
          libxrandr
          libxi
          libxcb
        ];
      in
      {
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
            wev # inspect input reaching clients
            renderdoc
            apitrace # GL call capture
            tracy # frame profiler (tracing-tracy)
            glslang # glslangValidator for GLSL ES shaders
            drm_info # planes / formats / modifiers for scanout debugging
            mesa-demos # eglinfo / es2gears
            openssl # TLS cert for scripts/dev-remote.sh (weston RDP)
          ];

          buildInputs = runtimeLibs;

          # smithay dlopen()s EGL/GLES and wayland-client; make them findable.
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;

          LIBCLANG_PATH = "${pkgs.libclang.lib}/lib";
          RUST_SRC_PATH = "${rustToolchain}/lib/rustlib/src/rust/library";
          RUST_BACKTRACE = "1";
          RUST_LOG = "info";

          shellHook = ''
            echo "wAyR dev shell — $(rustc --version)"
          '';
        };

        formatter = pkgs.nixpkgs-fmt;
      });
}
