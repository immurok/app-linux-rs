CC ?= gcc
CFLAGS = -fPIC -Wall -Wextra -O2
TARGET = pam_immurok.so

all: $(TARGET)

$(TARGET): pam_immurok.c auth_reply.h fp_policy.h socket_trust.h
	$(CC) $(CFLAGS) -shared -o $@ $< -lpam

test: test_fp_policy test_socket_trust test_auth_reply test_tty_wait
	./test_fp_policy
	./test_socket_trust
	./test_auth_reply
	./test_tty_wait

test_fp_policy: test_fp_policy.c fp_policy.h
	$(CC) -Wall -Wextra -O2 -o $@ test_fp_policy.c

test_socket_trust: test_socket_trust.c socket_trust.h
	$(CC) -Wall -Wextra -O2 -o $@ test_socket_trust.c

test_auth_reply: test_auth_reply.c auth_reply.h
	$(CC) -Wall -Wextra -O2 -o $@ test_auth_reply.c

test_tty_wait: test_tty_wait.c pam_immurok.c auth_reply.h fp_policy.h socket_trust.h
	$(CC) $(CFLAGS) -Wno-unused-parameter -o $@ $< -lpam -lutil

clean:
	rm -f $(TARGET) test_fp_policy test_socket_trust test_auth_reply test_tty_wait

.PHONY: all test clean
