// TLS, zstd and a Landlock version probe, which Rattle's library has no code for. ../src/foreign.rt has the other half, whose contracts are axioms.
//
// Nothing here opens a file, a socket or a descriptor, or waits. Bytes go in and out through the slices of a call, and no
// pointer to them is kept. A session is named by a number and not by a pointer, so a wrong or old one is only refused.
// Each session has a lock, so any thread may make any call at any time.

#include <limits.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

#include <openssl/bio.h>
#include <openssl/crypto.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/pem.h>
#include <openssl/ssl.h>
#include <openssl/x509.h>
#include <zstd.h>
#include <zstd_errors.h>

// Rattle's landlock_create_ruleset wrapper only admits flags == 0. VERSION takes no
// descriptor or user buffer. No Landlock support (including a disabled LSM) fails closed.
uint32_t metrics_landlock_version(void) {
	long abi = syscall(SYS_landlock_create_ruleset, NULL, 0, 1 /* LANDLOCK_CREATE_RULESET_VERSION */);
	return abi > 0 && abi <= UINT32_MAX ? (uint32_t)abi : 0;
}

// As in ../src/foreign.rt.
#define WAITS 0
#define CLOSED (-1)
#define FAILED (-2)

#define SESSIONS 4096
#define FINGERPRINT 32
// RFC 8446 section 5.2: one TLSCiphertext, including its five-byte header.
#define RECORD (5 + (1 << 14) + 256)

struct session {
	pthread_mutex_t lock;
	SSL *tls;
	BIO *network;
	// Goes up whenever the place is given up, so that an old number doesn't name the next session.
	uint32_t turn;
};

static struct session sessions[SESSIONS];
static pthread_once_t once = PTHREAD_ONCE_INIT;
static bool is_ready;

// Guards the context and where to look for a free place.
static pthread_mutex_t shared = PTHREAD_MUTEX_INITIALIZER;
static SSL_CTX *context;
static uint32_t next_place;

static void start(void) {
	// No configuration file is read, as the process may open none.
	if (OPENSSL_init_ssl(OPENSSL_INIT_NO_LOAD_CONFIG, NULL) != 1) return;
	for (size_t at = 0; at < SESSIONS; at++) {
		if (pthread_mutex_init(&sessions[at].lock, NULL) != 0) return;
	}
	is_ready = true;
}

static BIO *reader(const uint8_t *bytes, size_t len) {
	return len == 0 || len > INT_MAX ? NULL : BIO_new_mem_buf(bytes, (int)len);
}

static int choose(SSL *tls, const unsigned char **out, unsigned char *out_len, const unsigned char *in, unsigned int in_len, void *unused) {
	(void)tls;
	(void)unused;
	static const unsigned char http[] = "\x08http/1.1";
	unsigned char *chosen = NULL;
	if (SSL_select_next_proto(&chosen, out_len, http, sizeof http - 1, in, in_len) != OPENSSL_NPN_NEGOTIATED) return SSL_TLSEXT_ERR_ALERT_FATAL;
	*out = chosen;
	return SSL_TLSEXT_ERR_OK;
}

// A passphrase would be asked for on the terminal.
static int no_passphrase(char *out, int len, int is_write, void *unused) {
	(void)out;
	(void)len;
	(void)is_write;
	(void)unused;
	return -1;
}

static bool load_chain(SSL_CTX *made, BIO *from) {
	X509 *leaf = PEM_read_bio_X509_AUX(from, NULL, no_passphrase, NULL);
	bool is_loaded = leaf != NULL && SSL_CTX_use_certificate(made, leaf) == 1;
	X509_free(leaf);
	while (is_loaded) {
		X509 *next = PEM_read_bio_X509(from, NULL, no_passphrase, NULL);
		if (next == NULL) break;
		if (SSL_CTX_add0_chain_cert(made, next) != 1) {
			X509_free(next);
			return false;
		}
	}
	// The end of the text is an error to OpenSSL, and so is a broken block, which has another reason.
	unsigned long error = ERR_peek_last_error();
	return is_loaded && (error == 0 || (ERR_GET_LIB(error) == ERR_LIB_PEM && ERR_GET_REASON(error) == PEM_R_NO_START_LINE));
}

static bool load_key(SSL_CTX *made, BIO *from) {
	EVP_PKEY *key = PEM_read_bio_PrivateKey(from, NULL, no_passphrase, NULL);
	bool is_loaded = key != NULL && SSL_CTX_use_PrivateKey(made, key) == 1 && SSL_CTX_check_private_key(made) == 1;
	EVP_PKEY_free(key);
	return is_loaded;
}

static bool load_clients(SSL_CTX *made, BIO *from) {
	X509_STORE *store = SSL_CTX_get_cert_store(made);
	size_t count = 0;
	for (;;) {
		X509 *root = PEM_read_bio_X509(from, NULL, no_passphrase, NULL);
		if (root == NULL) break;
		bool is_added = X509_STORE_add_cert(store, root) == 1 && SSL_CTX_add_client_CA(made, root) == 1;
		X509_free(root);
		if (!is_added) return false;
		count++;
	}
	unsigned long error = ERR_peek_last_error();
	return count > 0 && ERR_GET_LIB(error) == ERR_LIB_PEM && ERR_GET_REASON(error) == PEM_R_NO_START_LINE;
}

static bool fill(SSL_CTX *made, BIO *chain, BIO *key, BIO *clients, bool is_required) {
	if (chain == NULL || key == NULL || clients == NULL) return false;
	if (SSL_CTX_set_min_proto_version(made, TLS1_3_VERSION) != 1) return false;
	SSL_CTX_set_options(made, SSL_OP_NO_TICKET | SSL_OP_CIPHER_SERVER_PREFERENCE);
	if (SSL_CTX_set_num_tickets(made, 0) != 1) return false;
	SSL_CTX_set_session_cache_mode(made, SSL_SESS_CACHE_OFF);
	SSL_CTX_set_mode(made, SSL_MODE_RELEASE_BUFFERS);
	SSL_CTX_set_alpn_select_cb(made, choose, NULL);
	SSL_CTX_set_verify(made, SSL_VERIFY_PEER | (is_required ? SSL_VERIFY_FAIL_IF_NO_PEER_CERT : 0), NULL);
	ERR_clear_error();
	if (!load_chain(made, chain)) return false;
	ERR_clear_error();
	if (!load_key(made, key)) return false;
	ERR_clear_error();
	return load_clients(made, clients);
}

// Takes the server's chain and key and the roots of its clients, each as PEM. Sessions from here on have them, and those
// that are open keep what they have. Without success, nothing changes.
bool metrics_tls_configure(const uint8_t *chain, size_t chain_len, const uint8_t *key, size_t key_len, const uint8_t *clients, size_t clients_len, bool is_required) {
	if (pthread_once(&once, start) != 0 || !is_ready) return false;
	SSL_CTX *made = SSL_CTX_new(TLS_server_method());
	if (made == NULL) return false;
	BIO *from[3] = {reader(chain, chain_len), reader(key, key_len), reader(clients, clients_len)};
	bool is_good = fill(made, from[0], from[1], from[2], is_required);
	for (size_t at = 0; at < 3; at++) BIO_free(from[at]);
	ERR_clear_error();
	if (!is_good) {
		SSL_CTX_free(made);
		return false;
	}
	pthread_mutex_lock(&shared);
	SSL_CTX *old = context;
	context = made;
	pthread_mutex_unlock(&shared);
	// Open sessions hold a reference of their own.
	SSL_CTX_free(old);
	return true;
}

// Locks the session of a number, or gives nothing.
static struct session *enter(uint64_t number) {
	if (pthread_once(&once, start) != 0 || !is_ready) return NULL;
	uint64_t place = number & 0xffffffff;
	if (place >= SESSIONS) return NULL;
	struct session *session = &sessions[place];
	pthread_mutex_lock(&session->lock);
	if (session->tls != NULL && session->turn == number >> 32) return session;
	pthread_mutex_unlock(&session->lock);
	return NULL;
}

static void leave(struct session *session) {
	ERR_clear_error();
	pthread_mutex_unlock(&session->lock);
}

static SSL *made_session(BIO **network) {
	pthread_mutex_lock(&shared);
	SSL *tls = context == NULL ? NULL : SSL_new(context);
	pthread_mutex_unlock(&shared);
	if (tls == NULL) return NULL;
	// Both directions are fixed size. A full buffer returns WANT_WRITE (also during a
	// multi-record handshake). The socket worker drains it before driving TLS again.
	BIO *internal = NULL;
	if (BIO_new_bio_pair(&internal, RECORD, network, RECORD) != 1) {
		SSL_free(tls);
		return NULL;
	}
	SSL_set_bio(tls, internal, internal);
	SSL_set_accept_state(tls);
	return tls;
}

// Starts the server's side of a session, and gives its number. All bits are set if there is no room or no configuration.
uint64_t metrics_tls_open(void) {
	if (pthread_once(&once, start) != 0 || !is_ready) return UINT64_MAX;
	BIO *network = NULL;
	SSL *tls = made_session(&network);
	ERR_clear_error();
	if (tls == NULL) return UINT64_MAX;
	pthread_mutex_lock(&shared);
	uint32_t from = next_place++;
	pthread_mutex_unlock(&shared);
	for (uint32_t step = 0; step < SESSIONS; step++) {
		uint32_t place = (from + step) % SESSIONS;
		struct session *session = &sessions[place];
		pthread_mutex_lock(&session->lock);
		if (session->tls == NULL) {
			session->tls = tls;
			session->network = network;
			uint64_t number = (uint64_t)session->turn << 32 | place;
			pthread_mutex_unlock(&session->lock);
			return number;
		}
		pthread_mutex_unlock(&session->lock);
	}
	SSL_free(tls);
	BIO_free(network);
	return UINT64_MAX;
}

// Ends a session, and says whether there was one.
bool metrics_tls_close(uint64_t number) {
	struct session *session = enter(number);
	if (session == NULL) return false;
	SSL_free(session->tls);
	BIO_free(session->network);
	session->network = NULL;
	session->tls = NULL;
	// The last turn is never given out, so that no number has all bits set.
	session->turn = session->turn >= UINT32_MAX - 1 ? 0 : session->turn + 1;
	leave(session);
	return true;
}

// Takes what the peer sent. Gives how many bytes it took, which is all of them.
int64_t metrics_tls_feed(uint64_t number, const uint8_t *bytes, size_t len) {
	if (len == 0) return 0;
	if (len > INT_MAX) return FAILED;
	struct session *session = enter(number);
	if (session == NULL) return FAILED;
	int taken = BIO_write(session->network, bytes, (int)len);
	leave(session);
	return taken == (int)len ? taken : FAILED;
}

// Fills the start of the buffer with what is to be sent to the peer, and gives how many bytes that was.
int64_t metrics_tls_drain(uint64_t number, uint8_t *out, size_t len) {
	if (len == 0) return 0;
	struct session *session = enter(number);
	if (session == NULL) return FAILED;
	int given = BIO_read(session->network, out, len > INT_MAX ? INT_MAX : (int)len);
	leave(session);
	return given > 0 ? given : 0;
}

static int64_t answer(SSL *tls, int result, size_t moved) {
	if (result == 1) return (int64_t)moved;
	switch (SSL_get_error(tls, result)) {
	case SSL_ERROR_WANT_READ:
	case SSL_ERROR_WANT_WRITE:
		return WAITS;
	case SSL_ERROR_ZERO_RETURN:
		return CLOSED;
	default:
		return FAILED;
	}
}

// Goes on with the handshake, and fills the start of the buffer with what the peer said. Gives how many bytes that was,
// or `WAITS`, `CLOSED` or `FAILED`. What is to be sent after any of them, such as an alert, is for `drain`.
int64_t metrics_tls_read(uint64_t number, uint8_t *out, size_t len) {
	if (len == 0) return WAITS;
	struct session *session = enter(number);
	if (session == NULL) return FAILED;
	ERR_clear_error();
	size_t moved = 0;
	int result = SSL_read_ex(session->tls, out, len, &moved);
	int64_t said = answer(session->tls, result, moved);
	leave(session);
	return said;
}

// Seals the start of the bytes for the peer, and gives how many that was.
int64_t metrics_tls_write(uint64_t number, const uint8_t *bytes, size_t len) {
	if (len == 0) return WAITS;
	struct session *session = enter(number);
	if (session == NULL) return FAILED;
	ERR_clear_error();
	size_t moved = 0;
	int result = SSL_write_ex(session->tls, bytes, len, &moved);
	int64_t said = answer(session->tls, result, moved);
	leave(session);
	return said;
}

// Tells the peer that nothing comes after this.
bool metrics_tls_finish(uint64_t number) {
	struct session *session = enter(number);
	if (session == NULL) return false;
	ERR_clear_error();
	int result = SSL_shutdown(session->tls);
	leave(session);
	return result >= 0;
}

// Fills the start of the buffer with the SHA-256 of the client's certificate, and gives its 32 bytes. Gives 0 if the peer
// showed none, or the handshake isn't over, or the certificate isn't from one of the roots.
int64_t metrics_tls_peer(uint64_t number, uint8_t *out, size_t len) {
	if (len < FINGERPRINT) return 0;
	struct session *session = enter(number);
	if (session == NULL) return 0;
	int64_t given = 0;
	X509 *shown = SSL_is_init_finished(session->tls) ? SSL_get0_peer_certificate(session->tls) : NULL;
	if (shown != NULL && SSL_get_verify_result(session->tls) == X509_V_OK) {
		unsigned char digest[EVP_MAX_MD_SIZE];
		unsigned int digest_len = 0;
		if (X509_digest(shown, EVP_sha256(), digest, &digest_len) == 1 && digest_len == FINGERPRINT) {
			memcpy(out, digest, FINGERPRINT);
			given = FINGERPRINT;
		}
	}
	leave(session);
	return given;
}

// How long the bytes may be once they are compressed, or 0 if they are too many.
uint64_t metrics_zstd_bound(uint64_t len) {
	size_t bound = ZSTD_compressBound(len);
	return ZSTD_isError(bound) ? 0 : bound;
}

// The one-shot calls reset the session for every frame. Only the workspace
// survives. A pthread key also reclaims it when a worker exits.
static pthread_once_t zstd_once = PTHREAD_ONCE_INIT;
static pthread_key_t encoder, decoder;
static bool zstd_ready;

static void free_encoder(void *ctx) { ZSTD_freeCCtx(ctx); }
static void free_decoder(void *ctx) { ZSTD_freeDCtx(ctx); }

static void zstd_start(void) {
	if (pthread_key_create(&encoder, free_encoder) != 0) return;
	if (pthread_key_create(&decoder, free_decoder) != 0) {
		pthread_key_delete(encoder);
		return;
	}
	zstd_ready = true;
}

// Compresses all of the bytes into one frame at the start of the buffer. Gives its length, or `FAILED`.
int64_t metrics_zstd_compress(const uint8_t *from, size_t from_len, uint8_t *out, size_t len, int32_t level) {
	if (pthread_once(&zstd_once, zstd_start) != 0 || !zstd_ready) return FAILED;
	ZSTD_CCtx *ctx = pthread_getspecific(encoder);
	if (ctx == NULL) {
		ctx = ZSTD_createCCtx();
		if (ctx == NULL) return FAILED;
		if (pthread_setspecific(encoder, ctx) != 0) {
			ZSTD_freeCCtx(ctx);
			return FAILED;
		}
	}
	size_t given = ZSTD_compressCCtx(ctx, out, len, from, from_len, level);
	return ZSTD_isError(given) || given > len || given > INT64_MAX ? FAILED : (int64_t)given;
}

// Returns the decoded length, -3 if the destination is too small, or FAILED on other errors.
int64_t metrics_zstd_decompress(const uint8_t *from, size_t from_len, uint8_t *out, size_t len) {
	if (pthread_once(&zstd_once, zstd_start) != 0 || !zstd_ready) return FAILED;
	ZSTD_DCtx *ctx = pthread_getspecific(decoder);
	if (ctx == NULL) {
		ctx = ZSTD_createDCtx();
		if (ctx == NULL) return FAILED;
		if (pthread_setspecific(decoder, ctx) != 0) {
			ZSTD_freeDCtx(ctx);
			return FAILED;
		}
	}
	size_t given = ZSTD_decompressDCtx(ctx, out, len, from, from_len);
	if (ZSTD_isError(given)) return ZSTD_getErrorCode(given) == ZSTD_error_dstSize_tooSmall ? -3 : FAILED;
	return given > len || given > INT64_MAX ? FAILED : (int64_t)given;
}
