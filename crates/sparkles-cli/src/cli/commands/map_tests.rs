use super::MapCmd;
use clap::{Command, Subcommand, error::ErrorKind};

#[test]
fn explicit_mapping_arguments() {
    let cli = MapCmd::augment_subcommands(Command::new("map"));
    let parse = |args: &str| {
        cli.clone()
            .try_get_matches_from(std::iter::once("map").chain(args.split_whitespace()))
    };
    for (kind, cases) in [
        (
            ErrorKind::MissingRequiredArgument,
            &[
                "apply people",
                "apply people --dataset ds",
                "apply people --server localhost",
                "apply --loc db",
            ][..],
        ),
        (
            ErrorKind::ArgumentConflict,
            &[
                "apply people --loc db --server localhost --dataset ds",
                "apply people --loc db --dataset ds",
                "apply people --loc db --insecure-http",
                "apply people --server localhost --dataset ds --dry-run",
                "apply people --server localhost --dataset ds --dry-run --source input=a.csv",
                "apply people --server localhost --dataset ds --max-json-mb 1",
                "apply people --server localhost --dataset ds --connection default=sqlite:db",
            ][..],
        ),
        (
            ErrorKind::UnknownArgument,
            &[
                "apply people --loc db -o out.nq",
                "apply people --loc db --output out.nq",
                "apply people --loc db --format nt",
                "apply people --loc db --mapping-kind rml",
                "render map.yml --loc db",
                "render map.yml --server localhost",
                "render map.yml --dataset ds",
                "render map.yml --insecure-http",
                "render map.yml --mode add",
                "render map.yml --dry-run",
                "render map.yml --message m",
            ][..],
        ),
    ] {
        for args in cases {
            let error = parse(args).expect_err(args);
            assert_eq!(error.kind(), kind, "{args}: {error}");
        }
    }
    for args in [
        "apply people --loc db --dry-run --max-json-mb 1 --connection default=sqlite:db",
        "apply people --server localhost --dataset ds --insecure-http",
        "run people --server localhost --dataset ds --dry-run",
    ] {
        parse(args).unwrap_or_else(|e| panic!("{args}: {e}"));
    }
}
