#!/usr/bin/env python3
"""Append mise's shell-quoted variadic arguments to a command without evaluating them."""
import os
import shlex
import sys

variable, flag, *command = sys.argv[1:]
for value in shlex.split(os.environ.get(variable, "")):
    if flag:
        command.append(flag)
    command.append(value)
os.execvp(command[0], command)
