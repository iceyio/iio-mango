{
  description = "Rotate the screen in mango from the accelerometer orientation";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      cargoToml = lib.importTOML ./Cargo.toml;
    in
    {
      packages = lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.rustPlatform.buildRustPackage {
            pname = cargoToml.package.name;
            inherit (cargoToml.package) version;
            src = self;
            cargoLock.lockFile = ./Cargo.lock;
            nativeBuildInputs = [ pkgs.makeWrapper ];
            # the tests run dbus-daemon and kill
            nativeCheckInputs = [
              pkgs.dbus
              pkgs.procps
            ];
            postInstall = ''
              wrapProgram $out/bin/${cargoToml.package.name} \
                --prefix PATH : ${
                  lib.makeBinPath [
                    pkgs.wlr-randr
                    pkgs.libnotify
                  ]
                }
            '';
            meta = {
              inherit (cargoToml.package) description;
              homepage = cargoToml.package.repository;
              license = lib.licenses.mit;
              mainProgram = cargoToml.package.name;
            };
          };
        }
      );
    };
}
