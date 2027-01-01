#!/bin/sh
# The fake `claude` of the planner tests: one file for all of them, linked to under other names. macOS checks
# every executable it has not seen before, which takes seconds each on a busy machine; the body of a fake is
# data beside the link and is never checked.
. "$0.body"
