#!/usr/bin/env bash
#
# Fills in this skeleton's placeholders with your package's details.
# Run it once from the repository root: ./configure.sh

set -euo pipefail

cd "$(dirname "$0")"

if ! command -v perl >/dev/null 2>&1; then
    echo "configure.sh needs perl to rewrite files." >&2
    exit 1
fi

# ask VAR "Question" "default" "regex" "hint"
ask() {
    local var=$1 question=$2 default=$3 pattern=$4 hint=$5 answer
    while true; do
        if [[ -n $default ]]; then
            read -r -p "$question [$default]: " answer || true
        else
            read -r -p "$question: " answer || true
        fi
        answer=${answer:-$default}
        if [[ $answer =~ $pattern ]]; then
            printf -v "$var" '%s' "$answer"
            return
        fi
        echo "  $hint" >&2
    done
}

lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }
upper() { printf '%s' "$1" | tr '[:lower:]' '[:upper:]'; }

# "laravel-invoice-pdf" -> "InvoicePdf"
studly() {
    printf '%s' "$1" | perl -pe 's/^laravel[-_]//; s/[-_]rs$//; s/(?:^|[-_])([a-z0-9])/\U$1/g'
}

# "InvoicePdf" -> "invoice-pdf"
kebab() {
    printf '%s' "$1" | perl -pe 's/(?<=[a-z0-9])([A-Z])/-$1/g; $_ = lc'
}

git_name=$(git config user.name 2>/dev/null || true)
git_email=$(git config user.email 2>/dev/null || true)
folder=$(lower "$(basename "$PWD")" | tr -c 'a-z0-9_-' '-' | sed 's/-*$//')
[[ $folder =~ ^[a-z][a-z0-9_-]*$ ]] || folder=""

no_quotes='^[^"\\]+$'
no_quotes_hint='Required, and must not contain double quotes or backslashes.'

ask author_name "Author name" "$git_name" "$no_quotes" "$no_quotes_hint"
ask author_email "Author email" "$git_email" '^[^"\\ <>]+@[^"\\ <>]+$' "Enter a valid email address."
ask vendor_slug "GitHub username or organisation" "" '^[A-Za-z0-9][A-Za-z0-9-]*$' "Letters, numbers, and dashes only."
ask crate_name "Crate name" "$folder" '^[a-z][a-z0-9_-]*$' "Lowercase letters, numbers, dashes, and underscores, starting with a letter."
ask package_description "Package description" "" "$no_quotes" "$no_quotes_hint"
ask studly_name "Type prefix (gives ${crate_name}'s XServiceProvider and XConfig)" "$(studly "$crate_name")" '^[A-Z][A-Za-z0-9]*$' "PascalCase, such as Invoices."
env_default=$(upper "$(kebab "$studly_name" | tr '-' '_')")
ask env_prefix "Environment variable prefix" "$env_default" '^[A-Z][A-Z0-9_]*$' "Uppercase letters, numbers, and underscores, such as INVOICES."

# ask_yn VAR "Question" "y|n"
ask_yn() {
    local var=$1 question=$2 default=$3 prompt answer
    [[ $default == y ]] && prompt="Y/n" || prompt="y/N"
    while true; do
        read -r -p "$question [$prompt]: " answer || true
        answer=$(lower "${answer:-$default}")
        case $answer in
            y | yes) printf -v "$var" 1; return ;;
            n | no) printf -v "$var" ''; return ;;
        esac
        echo "  Answer y or n." >&2
    done
}

ask_yn keep_migrations "Does the package ship database migrations?" n
ask_yn keep_views "Does the package ship views?" n
ask_yn keep_assets "Does the package ship assets (CSS, JavaScript, images)?" n

crate_ident=$(printf '%s' "$crate_name" | tr '-' '_')
slug=$(kebab "$studly_name")
snake=$(printf '%s' "$slug" | tr '-' '_')
yesno() { [[ -n $1 ]] && echo yes || echo no; }

cat <<EOF

  Crate:            $crate_name (use $crate_ident::...)
  Service provider: ${studly_name}ServiceProvider
  Config section:   ${studly_name}Config
  Env variables:    ${env_prefix}_*
  Example route:    GET /$slug
  Author:           $author_name <$author_email>
  Repository:       https://github.com/$vendor_slug/$crate_name
  Description:      $package_description
  Migrations:       $(yesno "$keep_migrations")$([[ -n $keep_migrations ]] && echo " (table ${snake}_greetings)")
  Views:            $(yesno "$keep_views")$([[ -n $keep_views ]] && echo " (namespace $slug)")
  Assets:           $(yesno "$keep_assets")$([[ -n $keep_assets ]] && echo " (served at /vendor/$slug/)")

EOF

read -r -p "Apply these values? [Y/n]: " confirm || true
if [[ $(lower "${confirm:-y}") != y* ]]; then
    echo "Nothing changed."
    exit 1
fi

export CRATE_NAME=$crate_name CRATE_IDENT=$crate_ident STUDLY_NAME=$studly_name \
    ENV_PREFIX=$env_prefix SLUG=$slug AUTHOR_NAME=$author_name AUTHOR_EMAIL=$author_email \
    VENDOR_SLUG=$vendor_slug PACKAGE_DESCRIPTION=$package_description YEAR=$(date +%Y) \
    SNAKE=$snake KEEP_MIGRATIONS=$keep_migrations KEEP_VIEWS=$keep_views KEEP_ASSETS=$keep_assets

# Remove the files of the parts you don't need.
[[ -n $keep_migrations ]] || rm -rf build.rs database .agents/skills/adding-migrations
[[ -n $keep_views ]] || rm -rf resources
[[ -n $keep_assets ]] || rm -rf public

# Give the example migration your table name and today's timestamp.
if [[ -n $keep_migrations ]]; then
    mv database/migrations/*_create_skeleton_greetings_table.rs \
        "database/migrations/$(date -u +%Y_%m_%d_%H%M%S)_create_${snake}_greetings_table.rs"
fi

# Each optional part is wrapped in marker comment lines, such as
# `// <views>` ... `// </views>`. Kept parts lose only the marker lines; other
# parts are removed along with everything between their markers.
#
# Then one replacement pass per file, longest placeholders first, so a replaced
# value is never replaced again (for example a crate name containing "skeleton").
find . -type f \
    -not -path './.git/*' -not -path './target/*' -not -name 'configure.sh' -not -name 'Cargo.lock' \
    -print0 | xargs -0 perl -0pi -e '
        BEGIN {
            %map = (
                "laravel-skeleton"     => $ENV{CRATE_NAME},
                "laravel_skeleton"     => $ENV{CRATE_IDENT},
                "skeleton_greetings"   => "$ENV{SNAKE}_greetings",
                "Skeleton"             => $ENV{STUDLY_NAME},
                "SKELETON"             => $ENV{ENV_PREFIX},
                "skeleton"             => $ENV{SLUG},
                ":author_name"         => $ENV{AUTHOR_NAME},
                ":author_email"        => $ENV{AUTHOR_EMAIL},
                ":vendor_slug"         => $ENV{VENDOR_SLUG},
                ":package_description" => $ENV{PACKAGE_DESCRIPTION},
                ":year"                => $ENV{YEAR},
            );
        }
        s/<!--delete-->.*?<!--\/delete-->\n//s;
        my $c = qr/^[ \t]*(?:#|\/\/|\{#|<!--)[ \t]*/m;
        for my $part (qw(migrations views assets)) {
            if ($ENV{"KEEP_" . uc $part}) {
                s/$c<\/?$part>[^\n]*\n//g;
            } else {
                s/$c<$part>[^\n]*\n.*?$c<\/$part>[^\n]*\n//gs;
            }
        }
        s/features = \[\n\] \}/features = [] }/g;
        s/(laravel-skeleton|laravel_skeleton|skeleton_greetings|Skeleton|SKELETON|skeleton|:author_name|:author_email|:vendor_slug|:package_description|:year)/$map{$1}/g;
    '

rm -f Cargo.lock configure.sh

# Longer names can push lines past rustfmt's width.
if command -v cargo >/dev/null 2>&1; then
    cargo fmt >/dev/null 2>&1 || true
fi

echo
echo "Done. Run \`cargo test\` to build and test $crate_name."
