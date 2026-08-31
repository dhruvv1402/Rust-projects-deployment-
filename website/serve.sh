#!/usr/bin/env bash
# Serves the site locally. Any static server works; this needs only Python.
cd "$(dirname "$0")"
echo "Serving on http://localhost:8080  (Ctrl+C to stop)"
python -m http.server 8080
