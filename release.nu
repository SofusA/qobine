let date = date now | format date "%Y-%m-%d"
let cargo_version = date now | format date "%Y.%-m.%-d"
let tag = $"v($date)"
let unreleased = "unreleased.md"

# Ensure unreleased.md exists
if not ($unreleased | path exists) {
    error make {msg: $"Missing ($unreleased)"}
}

# Ensure working copy is clean
let diff = jj diff --summary | str trim

if ($diff | is-not-empty) {
    error make {msg: "Working copy contains changes."}
}

# Read release notes before clearing the file
let release_notes = open --raw $unreleased

if ($release_notes | str trim | is-empty) {
    error make {msg: $"($unreleased) is empty."}
}

# Clear unreleased.md for the next release
"" | save --force $unreleased

# Update Cargo version
open Cargo.toml
| update workspace.package.version $cargo_version
| save --force Cargo.toml

# Make sure cargo.lock is up do date
just init-database
cargo build

# Commit the release metadata
jj commit -m $"Release ($tag)"

# Push branch/bookmarks
jj bookmark set main -r @-
jj git push --bookmark main

# Get the commit referenced by main
let main_commit = jj log -r main --no-graph -T "commit_id" | str trim

# Create and push the tag
git tag $tag $main_commit
git push origin $tag

# Create GitHub release
gh release create $tag --title $tag --notes $release_notes

print $"Created release ($tag)"
