#!/usr/bin/env python3
"""Codex PostToolUse hook: checks the Prism files a patch touched.

Exit status 2 hands stderr back to the model.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

call = json.load(sys.stdin)
patch = call["tool_input"]["command"]
named = re.findall(r"^\*\*\* (?:Add File|Update File|Move to): (.+\.pr)\s*$", patch, re.M)
files = [f for f in dict.fromkeys(named) if Path(call["cwd"], f).is_file()]

try:
    checks = [
        subprocess.Popen(
            ["prism", "check", f],
            cwd=call["cwd"],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        for f in files
    ]
except FileNotFoundError:
    sys.exit("prism is not on PATH")

reports = [(check.communicate()[0], check.returncode) for check in checks]
failed = [report.strip() for report, status in reports if status]
if failed:
    print("\n\n".join(failed), file=sys.stderr)
    sys.exit(2)
