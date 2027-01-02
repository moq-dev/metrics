// Exercise the same statically linked verifier as the server. Node provides
// a raw public key, a signature and the exact JWS signing input, in that order.
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>

bool metrics_verify_ed25519(const uint8_t *, size_t, const uint8_t *, size_t, const uint8_t *, size_t);

int main(void) {
	uint8_t key[32], signature[64], input[(16 << 10) + 1] = {0};
	assert(fread(key, 1, sizeof key, stdin) == sizeof key);
	assert(fread(signature, 1, sizeof signature, stdin) == sizeof signature);
	size_t n = fread(input, 1, sizeof input, stdin);
	assert(n > 0 && n < sizeof input && feof(stdin));
	assert(metrics_verify_ed25519(key, 32, input, n, signature, 64));
	assert(!metrics_verify_ed25519(key, 31, input, n, signature, 64));
	assert(!metrics_verify_ed25519(key, 32, input, n, signature, 63));
	assert(!metrics_verify_ed25519(key, 32, input, n - 1, signature, 64));
	assert(!metrics_verify_ed25519(key, 32, input, sizeof input, signature, 64));
	signature[0] ^= 1;
	assert(!metrics_verify_ed25519(key, 32, input, n, signature, 64));
	signature[0] ^= 1;
	input[0] ^= 1;
	assert(!metrics_verify_ed25519(key, 32, input, n, signature, 64));
	input[0] ^= 1;
	key[0] ^= 1;
	assert(!metrics_verify_ed25519(key, 32, input, n, signature, 64));
	return 0;
}
