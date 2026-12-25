/*
 * List the merge gate of a branch and its run history through the C interface.
 *
 *   cc -std=c11 -I crates/sparkles-ffi/include crates/sparkles-ffi/examples/gate.c \
 *      -L target/debug -lsparkles_ffi -o gate
 *   LD_LIBRARY_PATH=target/debug ./gate DATABASE [BRANCH]
 */
#include <inttypes.h>
#include <stdio.h>

#include "sparkles.h"

static int fail(const char *what, sparkles_error *error) {
    const char *details = sparkles_error_details(error);
    fprintf(stderr, "%s: %s: %s\n", what, sparkles_error_code(error),
            sparkles_error_message(error));
    if (details != NULL) {
        fprintf(stderr, "%s\n", details);
    }
    sparkles_error_free(error);
    return 1;
}

int main(int argc, char **argv) {
    const char *branch = argc > 2 ? argv[2] : "main";
    sparkles_dataset *dataset = NULL;
    sparkles_operation *operation = NULL;
    sparkles_error *error = NULL;
    const char *json = NULL;
    int code = 0;

    if (argc < 2) {
        fprintf(stderr, "usage: %s DATABASE [BRANCH]\n", argv[0]);
        return 2;
    }
    if (sparkles_abi_version() != SPARKLES_C_ABI_VERSION) {
        fprintf(stderr, "the library has C ABI version %" PRIu32 ", not %d\n",
                sparkles_abi_version(), SPARKLES_C_ABI_VERSION);
        return 1;
    }
    if (sparkles_dataset_open(argv[1], SPARKLES_OPEN_READ_ONLY, &dataset, &error) !=
        SPARKLES_OK) {
        return fail("open", error);
    }

    operation = sparkles_operation_new(30000);
    if (operation == NULL) {
        fprintf(stderr, "cannot create an operation\n");
        sparkles_dataset_close(dataset);
        return 1;
    }
    if (sparkles_gate_get(dataset, branch, operation, &json, &error) != SPARKLES_OK) {
        code = fail("gate", error);
    } else {
        printf("%s\n", json);
        sparkles_string_free(json);
        if (sparkles_gate_runs(dataset, branch, NULL, 0, operation, &json, &error) !=
            SPARKLES_OK) {
            code = fail("runs", error);
        } else {
            printf("%s\n", json);
            sparkles_string_free(json);
        }
    }

    sparkles_operation_free(operation);
    sparkles_dataset_close(dataset);
    return code;
}
