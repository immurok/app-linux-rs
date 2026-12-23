/* Exercise the real PAM wait loop on a private controlling terminal.
 * No sudo, device, PAM configuration or system daemon is involved. */
#include <assert.h>
#include <poll.h>
#include <pty.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include "pam_immurok.c"

void pam_syslog(const pam_handle_t *pamh, int priority, const char *fmt, ...) {}

static void expect_prompt(int master) {
    char output[1024] = {0};
    size_t used = 0;
    while (!strstr(output, "Please verify your fingerprint")) {
        ssize_t n = read(master, output + used, sizeof(output) - used - 1);
        assert(n > 0);
        used += n;
    }
}

enum scenario { KEY, PASTE, ENTER, INTERRUPT, BOTH_READY, TERMINATE, APPROVE, DENY, TIMEOUT, NO_TTY };

static void check(enum scenario test) {
    int master, slave, pair[2], status;
    struct termios before, after;
    assert(openpty(&master, &slave, NULL, NULL, NULL) == 0);
    assert(tcgetattr(slave, &before) == 0);
    before.c_lflag |= ICANON | ECHO | ECHONL | ISIG;
    before.c_cc[VMIN] = 4;
    before.c_cc[VTIME] = 2;
    assert(tcsetattr(slave, TCSANOW, &before) == 0);
    assert(socketpair(AF_UNIX, SOCK_STREAM, 0, pair) == 0);
    if (test == BOTH_READY) {
        /* Enter with both a complete line and approval already queued. */
        assert(write(master, "x\n", 2) == 2);
        assert(write(pair[0], "OK\n", 3) == 3);
    }
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        close(master);
        close(pair[0]);
        assert(setsid() >= 0);
        if (test != NO_TTY)
            assert(ioctl(slave, TIOCSCTTY, 0) == 0);
        alarm(5);
        int rc = wait_for_reply(NULL, "test", pair[1], test == TIMEOUT ? 1 : 10);
        _exit(rc);
    }
    close(pair[1]);
    if (test != NO_TTY)
        expect_prompt(master);
    if (test == KEY || test == PASTE || test == ENTER || test == INTERRUPT) {
        char bytes[512];
        memset(bytes, 'x', sizeof(bytes));
        if (test == ENTER) bytes[0] = '\n';
        if (test == INTERRUPT) bytes[0] = 3;
        size_t count = test == PASTE ? sizeof(bytes) : 1;
        assert(write(master, bytes, count) == (ssize_t)count);
    } else if (test == TERMINATE) {
        assert(kill(pid, SIGTERM) == 0);
    } else if (test != TIMEOUT && test != BOTH_READY) {
        const char *reply = test == DENY ? "DENY\n" : "OK\n";
        assert(write(pair[0], reply, strlen(reply)) == (ssize_t)strlen(reply));
    }
    struct pollfd done = { .fd = pair[0], .events = POLLIN };
    assert(poll(&done, 1, test == TIMEOUT ? 3000 : 1500) == 1);
    assert(waitpid(pid, &status, 0) == pid);
    if (test == TERMINATE) {
        assert(WIFSIGNALED(status) && WTERMSIG(status) == SIGTERM);
    } else {
        int success = test == APPROVE || test == NO_TTY;
        assert(WIFEXITED(status));
        assert(WEXITSTATUS(status) == (success ? PAM_SUCCESS : PAM_AUTH_ERR));
    }
    assert(tcgetattr(slave, &after) == 0);
    assert(before.c_lflag == after.c_lflag);
    assert(memcmp(before.c_cc, after.c_cc, sizeof(before.c_cc)) == 0);
    if (test == KEY || test == PASTE || test == ENTER) {
        /* No echo, and no partial canonical line for the next reader. */
        char buf[2048];
        assert(fcntl(master, F_SETFL, O_NONBLOCK) == 0);
        ssize_t n;
        while ((n = read(master, buf, sizeof(buf))) > 0) {
            assert(!memchr(buf, 'x', n));
            assert(!memchr(buf, '\n', n));
        }
        assert(write(master, "\n", 1) == 1);
        assert(read(slave, buf, sizeof(buf)) == 1 && buf[0] == '\n');
    }
    close(pair[0]);
    close(master);
    close(slave);
}

int main(void) {
    alarm(20);
    for (int i = KEY; i <= NO_TTY; i++)
        check(i);
    puts("test_tty_wait: OK");
    return 0;
}
