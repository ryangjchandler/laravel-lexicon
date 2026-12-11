#!/bin/sh
# Starts the app, and with LEXICON_UPSTREAM set, an agent beside it that the app sends its
# searches to. The agent needs `lexicon-server` on the PATH or in ./bin, such as from a release:
#
#     mkdir -p bin && curl -L https://github.com/ryangjchandler/laravel-lexicon/releases/download/v0.6.0/lexicon-server-v0.6.0-x86_64-unknown-linux-gnu.tar.gz \
#       | tar xz --strip-components=1 -C bin
set -e
cd "$(dirname "$0")"
PATH="$PWD/bin:$PATH"

if [ -n "$LEXICON_UPSTREAM" ]; then
    # The platform's PORT is the app's, so the agent takes its own port explicitly.
    LEXICON_MODE=agent LEXICON_LISTEN=127.0.0.1:7700 lexicon-server &
    export LEXICON_URL=http://127.0.0.1:7700
fi

exec "${BENCH_APP:-./lexicon-bench-app}"
