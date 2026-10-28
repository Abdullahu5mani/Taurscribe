// Execs a program as its own "responsible process" for macOS privacy (TCC).
// Started from a terminal or an IDE, an app's permission checks are otherwise
// made for that parent app (e.g. the terminal), which cannot answer an audio-capture
// prompt and gets refused. POSIX_SPAWN_SETEXEC keeps the same pid.
#include <spawn.h>
#include <stdio.h>
extern char **environ;
extern int responsibility_spawnattrs_setdisclaim(posix_spawnattr_t *attrs, int disclaim);
int main(int argc, char **argv) {
    if (argc < 2) { fprintf(stderr, "usage: disclaim <program> [args...]\n"); return 2; }
    posix_spawnattr_t attrs;
    posix_spawnattr_init(&attrs);
    posix_spawnattr_setflags(&attrs, POSIX_SPAWN_SETEXEC);
    responsibility_spawnattrs_setdisclaim(&attrs, 1);
    pid_t pid;
    int rc = posix_spawn(&pid, argv[1], NULL, &attrs, argv + 1, environ);
    fprintf(stderr, "disclaim: could not start %s (%d)\n", argv[1], rc);
    return 1;
}
