/*
 * The C interface of the Sparkles native library (libsparkles_ffi).
 *
 * It opens an existing database directory and manages the merge gates of its protected
 * branches: the required suites, the run history and administrator overrides.
 *
 * Status and errors. Every call that can fail returns a sparkles_status. When it is not
 * SPARKLES_OK and `error` is not NULL, *error receives an error that the caller frees with
 * sparkles_error_free. On success *error is NULL. Output parameters other than `error`
 * must not be NULL, and hold NULL after a failure. No call unwinds into C.
 *
 * Memory. A handle or string the library returns belongs to the caller, who frees it once
 * with the matching function and never with free(). Each of those functions accepts NULL.
 * The library copies every argument it keeps, so the caller keeps its own strings. A
 * returned string is read-only until it is freed.
 *
 * Text. Strings are NUL-terminated UTF-8. Text that is not UTF-8 is refused with
 * SPARKLES_INVALID.
 *
 * Threads. A dataset and an operation may be used from several threads at once. Closing
 * or freeing one must not overlap with a call that uses it.
 */
#ifndef SPARKLES_H
#define SPARKLES_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * The version of this interface. A change that breaks a compiled caller raises it. New
 * functions and new status values do not, so a caller handles a status it does not know
 * as a failure.
 */
#define SPARKLES_C_ABI_VERSION 1

/* The version the loaded library implements, to compare with SPARKLES_C_ABI_VERSION. */
uint32_t sparkles_abi_version(void);

typedef int32_t sparkles_status;

#define SPARKLES_OK 0
/* an argument or a definition is invalid */
#define SPARKLES_INVALID 1
#define SPARKLES_NOT_FOUND 2
/* the dataset was opened read-only, or the engine does not permit the call */
#define SPARKLES_NOT_PERMITTED 3
/* the state of the dataset refuses the call, such as a branch head that moved */
#define SPARKLES_CONFLICT 4
/* a branch is not the one the caller named by id */
#define SPARKLES_PRECONDITION_FAILED 5
/* a merge gate or a write guard refused the write */
#define SPARKLES_REJECTED 6
#define SPARKLES_UNSUPPORTED 7
#define SPARKLES_TIMEOUT 8
#define SPARKLES_CANCELLED 9
#define SPARKLES_BUDGET_EXCEEDED 10
/* another process or writer holds the database */
#define SPARKLES_LOCKED 11
#define SPARKLES_IO 12
/* a defect in the library, whose message says what failed */
#define SPARKLES_PANIC 13
#define SPARKLES_OTHER 14

typedef struct sparkles_dataset sparkles_dataset;
typedef struct sparkles_operation sparkles_operation;
typedef struct sparkles_error sparkles_error;

/* ---- errors and strings ---- */

/* The status of an error, or SPARKLES_OK for NULL. */
sparkles_status sparkles_error_status(const sparkles_error *error);

/*
 * The stable code, such as "gate-failed" or "head-moved", which the HTTP API and the other
 * bindings use too. This string, the message and the details belong to the error and live
 * until it is freed. Each is NULL for a NULL error.
 */
const char *sparkles_error_code(const sparkles_error *error);
const char *sparkles_error_message(const sparkles_error *error);

/*
 * A JSON object with what the message cannot carry, or NULL. A refused gate gives
 * {"gate": VERDICT}, whose source and target hold the branch ids and heads that an
 * override must name, and whose suites list the blocking checks.
 */
const char *sparkles_error_details(const sparkles_error *error);

void sparkles_error_free(sparkles_error *error);

/*
 * Free a string that an output parameter received. The string must be as the library
 * returned it: the library finds its length again to free it, so a caller that casts
 * `const` away and writes to it, as an in-place parser does, corrupts the heap. Such a
 * caller parses a copy.
 */
void sparkles_string_free(const char *string);

/* ---- operations ---- */

/*
 * A handle that cancels the calls it is given to and bounds their time. The deadline runs
 * from this call, timeout_ms later, and 0 sets none. NULL means that a defect in the
 * library prevented it. A call given NULL runs without a deadline, so check for it.
 */
sparkles_operation *sparkles_operation_new(uint64_t timeout_ms);

/* Stop the calls that use the operation, from any thread. */
void sparkles_operation_cancel(const sparkles_operation *operation);

void sparkles_operation_free(sparkles_operation *operation);

/* ---- datasets ---- */

/* Refuse every write through this handle with SPARKLES_NOT_PERMITTED. */
#define SPARKLES_OPEN_READ_ONLY 1u

/*
 * Open an existing database directory. The call never creates one. `flags` is 0 or
 * SPARKLES_OPEN_READ_ONLY, and any other bit is refused. The handle holds the directory's
 * lock until it is closed.
 */
sparkles_status sparkles_dataset_open(const char *path, uint32_t flags,
                                      sparkles_dataset **dataset,
                                      sparkles_error **error);

void sparkles_dataset_close(sparkles_dataset *dataset);

/* ---- merge gates ---- */

/*
 * Each call returns its result as JSON in *json, which the caller frees with
 * sparkles_string_free. `operation` may be NULL.
 *
 * Whoever holds the database directory has full authority over it, so these calls check no
 * identity. A server checks the caller's access level on its own API.
 */

/*
 * The suites that merges into `branch` must pass, as an array of
 * {"iri", "revision", "inputs"}. "inputs" maps each graph that the suite reads, such as a
 * shapes graph, to its pinned digest, and is absent when there is none. The array is empty
 * for a branch without a gate.
 */
sparkles_status sparkles_gate_get(const sparkles_dataset *dataset, const char *branch,
                                  const sparkles_operation *operation, const char **json,
                                  sparkles_error **error);

/*
 * Require `count` suites on merges into `branch`, which must be protected, each pinned at
 * the revision the branch holds now. The list replaces the earlier one, and a count of 0
 * removes the requirement, for which `suites` may be NULL. The result is the new list, as
 * sparkles_gate_get gives it.
 */
sparkles_status sparkles_gate_set(const sparkles_dataset *dataset, const char *branch,
                                  const char *const *suites, size_t count,
                                  const sparkles_operation *operation, const char **json,
                                  sparkles_error **error);

/*
 * The run records of the gated merges into `branch`, oldest first, as
 * {"branch", "runs", "next"}. `after` is NULL for the first page and otherwise points to
 * the "next" of the previous page. `limit` is 1 to 1000, and 0 means 50. A page ends with a
 * whole merge, and "next" is null on the last page.
 */
sparkles_status sparkles_gate_runs(const sparkles_dataset *dataset, const char *branch,
                                   const uint64_t *after, uint32_t limit,
                                   const sparkles_operation *operation, const char **json,
                                   sparkles_error **error);

/*
 * Merge although a required suite fails, and record who overrode it and why. The request is
 * a JSON object that needs all of
 *   "source", "target"                  the branch names
 *   "expectSource", "expectTarget"      the heads that were reviewed
 *   "expectSourceId", "expectTargetId"  the ids of the branches that were reviewed
 *   "reason"                            why the merge is right although the gate fails
 *   "checks"                            the IRIs of the checks the override accepts
 * A check that blocks the merge and is not listed refuses it with SPARKLES_REJECTED and the
 * code "gate-failed". The result is the merge report. A merge stopped by conflicts writes
 * nothing and succeeds with {"conflicts": REPORT}, so the caller looks for that key.
 */
sparkles_status sparkles_gate_merge(const sparkles_dataset *dataset, const char *request,
                                    const sparkles_operation *operation, const char **json,
                                    sparkles_error **error);

#ifdef __cplusplus
}
#endif

#endif /* SPARKLES_H */
