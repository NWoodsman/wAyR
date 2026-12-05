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
          # Session entry for display managers, its wrapper and systemd target, and the
          # portal choice for XDG_CURRENT_DESKTOP=wAyR.
          postInstall = ''
            install -Dm755 data/wayr-session $out/bin/wayr-session
            install -Dm755 scripts/fetch-scenes.sh $out/bin/wayr-fetch-scenes
            wrapProgram $out/bin/wayr-fetch-scenes \
              --prefix PATH : ${pkgs.lib.makeBinPath [ pkgs.curl pkgs.coreutils ]}
            install -Dm644 data/wayr.desktop $out/share/wayland-sessions/wayr.desktop
            substituteInPlace $out/share/wayland-sessions/wayr.desktop \
              --replace-fail "Exec=wayr-session" "Exec=$out/bin/wayr-session"
            install -Dm644 data/wayr-session.target $out/share/systemd/user/wayr-session.target
            install -Dm644 data/wayr-portals.conf $out/share/xdg-desktop-portal/wayr-portals.conf
          '';
          passthru.providedSessions = [ "wayr" ];
          postFixup = ''
            wrapProgram $out/bin/wayr \
              --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath runtimeLibs} \
              --suffix XCURSOR_PATH : ${pkgs.adwaita-icon-theme}/share/icons \
              --set-default XCURSOR_THEME Adwaita \
              --set-default XCURSOR_SIZE 24 \
              --suffix PATH : ${pkgs.lib.makeBinPath [ pkgs.xwayland-satellite pkgs.xwayland ]}
          '';
          meta = {
            description = "3D spatial Wayland compositor";
            homepage = "https://github.com/NWoodsman/wAyR";
            license = pkgs.lib.licenses.asl20;
            platforms = pkgs.lib.platforms.linux;
            mainProgram = "wayr";
          };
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
      }) // {
      # NixOS: `programs.wayr.enable = true;` installs wAyR as a session for display
      # managers, with portals (wlr for screen capture, gtk otherwise) and its systemd
      # user target.
      nixosModules.default = { config, lib, pkgs, ... }:
        let cfg = config.programs.wayr;
        in {
          options.programs.wayr = {
            enable = lib.mkEnableOption "wAyR, a 3D spatial Wayland compositor";
            package = lib.mkOption {
              type = lib.types.package;
              default = self.packages.${pkgs.stdenv.hostPlatform.system}.wayr;
              defaultText = lib.literalExpression "wAyR's flake package";
              description = "The wAyR package.";
            };
          };
          config = lib.mkIf cfg.enable {
            environment.systemPackages = [ cfg.package ];
            services.displayManager.sessionPackages = [ cfg.package ];
            systemd.packages = [ cfg.package ];
            hardware.graphics.enable = lib.mkDefault true;
            security.polkit.enable = lib.mkDefault true;
            # swaylock authenticates through its own PAM service; without it, it can't unlock.
            security.pam.services.swaylock = { };
            xdg.portal = {
              enable = lib.mkDefault true;
              wlr.enable = lib.mkDefault true;
              extraPortals = [ pkgs.xdg-desktop-portal-gtk ];
              configPackages = [ cfg.package ];
            };
          };
        };

      # home-manager: `programs.wayr.settings` becomes ~/.config/wayr/config.toml (see
      # docs/config.example.toml); wAyR reloads it when home-manager switches.
      homeManagerModules.default = { config, lib, pkgs, ... }:
        let
          cfg = config.programs.wayr;
          toml = pkgs.formats.toml { };
        in {
          options.programs.wayr = {
            enable = lib.mkEnableOption "wAyR, a 3D spatial Wayland compositor";
            package = lib.mkOption {
              type = lib.types.nullOr lib.types.package;
              default = self.packages.${pkgs.stdenv.hostPlatform.system}.wayr;
              defaultText = lib.literalExpression "wAyR's flake package";
              description = "The wAyR package (null when the NixOS module installs it).";
            };
            settings = lib.mkOption {
              type = toml.type;
              default = { };
              example = lib.literalExpression ''
                {
                  startup.exec = [ "waybar" "mako" ];
                  input.keyboard = { layout = "us,de"; options = "caps:escape"; };
                  output.scale = 1.5;
                }
              '';
              description = "Contents of ~/.config/wayr/config.toml.";
            };
          };
          config = lib.mkIf cfg.enable {
            home.packages = lib.optional (cfg.package != null) cfg.package;
            xdg.configFile."wayr/config.toml" = lib.mkIf (cfg.settings != { }) {
              source = toml.generate "wayr-config.toml" cfg.settings;
            };
          };
        };
    };
}
