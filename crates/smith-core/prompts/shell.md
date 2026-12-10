Running commands:
- Use shell for builds, tests, linters and git. Use the file tools, not cat/sed/echo, to read and change files.
- Commands run without a terminal or input and with a minimal environment (no API keys). Don't start interactive programs, editors, pagers, or servers that never exit.
- Prefer simple commands: lines with $(...), subshells, here-documents or sh -c always need the user's approval, and may be refused.
- If a command is refused, don't retry it in another form; say what you wanted to run and why.
