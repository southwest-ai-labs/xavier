#!/bin/bash
# DevLog generator script
# Usage: ./scripts/generate-devlog-post.sh <title> <body> <issue_number>
set -euo pipefail

DATE=$(date +%Y-%m-%d)
TITLE="$1"
RAW_BODY="$2"
NUM="${3//[^0-9]/}"

# Sanitize slug with safe fallback if title is empty or non-ASCII
SLUG=$(echo "$TITLE" | tr '[:upper:]' '[:lower:]' | sed 's/[^a-z0-9]/-/g' | sed 's/--*/-/g' | sed 's/^-//' | sed 's/-$//')
if [ -z "$SLUG" ]; then
  SLUG="issue-${NUM:-unknown}"
fi
FILENAME="docs/devlog/${DATE}-${SLUG}.md"

# Sanitize body to avoid stored XSS / script injection in MDX / static site builds
SANITIZED_BODY=$(echo "$RAW_BODY" | sed -e 's/<script[^>]*>/<!-- script removed -->/gI' -e 's/<\/script>/<!-- \/script removed -->/gI')

cat > "$FILENAME" << EOF
# ${TITLE}

**Date**: ${DATE}
**Author**: Community Contribution
**Tags**: [generated, devlog]
**Source**: Issue #${NUM}

${SANITIZED_BODY}

---

_This DevLog post was auto-generated from issue #${NUM}._
EOF

echo "Post created: ${FILENAME}"
echo "filename=${FILENAME}"
