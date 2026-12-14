# OCI images for running Circular in containers, in metor-ci's form (`metor-ci/nix/images.nix`).
#
# Tagged `dev` so a Kubernetes manifest can name the image without knowing the Nix hash; load a
# new build and restart the pods to pick it up.
{
  pkgs,
  circular,
  bgeSmall,
}: let
  inherit (pkgs) dockerTools;

  cacert = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";

  sslEnv = [
    "SSL_CERT_FILE=${cacert}"
    "NIX_SSL_CERT_FILE=${cacert}"
  ];
in {
  # The server, with the GUI embedded and the search model at
  # `/share/circular/bge-small-en-v1.5` (D93). Configured by a file mounted at
  # `/etc/circular/circular.toml`, which should set `listen = "0.0.0.0:8080"` (the default
  # listens on loopback only) and `[server.search] model_dir` to the model's path.
  server = dockerTools.buildLayeredImage {
    name = "circular-server";
    tag = "dev";
    contents = [circular bgeSmall pkgs.cacert dockerTools.fakeNss];
    config = {
      Entrypoint = ["${circular}/bin/circular"];
      Cmd = ["serve"];
      Env =
        sslEnv
        ++ [
          "CIRCULAR_CONFIG=/etc/circular/circular.toml"
        ];
      ExposedPorts."8080/tcp" = {};
      User = "65534:65534";
    };
  };
}
