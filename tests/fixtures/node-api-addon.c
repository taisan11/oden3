#include <assert.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct env *env_t;
typedef struct value *value_t;
typedef struct cb_info *info_t;
typedef struct ref *ref_t;
typedef struct scope *scope_t;
typedef struct deferred *deferred_t;
typedef value_t (*callback_t)(env_t, info_t);
typedef void (*finalize_t)(env_t, void *, void *);

typedef struct {
    const char *utf8name;
    value_t name;
    callback_t method, getter, setter;
    value_t value;
    int attributes;
    void *data;
} property_t;

typedef struct {
    const char *message;
    void *engine_reserved;
    uint32_t engine_error_code;
    int status;
} error_info_t;

typedef struct {
    uint32_t major, minor, patch;
    const char *release;
} version_t;

extern int napi_create_int32(env_t, int, value_t *);
extern int napi_get_value_int32(env_t, value_t, int *);
extern int napi_set_named_property(env_t, value_t, const char *, value_t);
extern int napi_create_function(env_t, const char *, size_t, callback_t, void *, value_t *);
extern int napi_call_function(env_t, value_t, value_t, size_t, const value_t *, value_t *);
extern int napi_get_cb_info(env_t, info_t, size_t *, value_t *, value_t *, void **);
extern int napi_get_new_target(env_t, info_t, value_t *);
extern int napi_typeof(env_t, value_t, int *);
extern int napi_open_escapable_handle_scope(env_t, scope_t *);
extern int napi_escape_handle(env_t, scope_t, value_t, value_t *);
extern int napi_close_escapable_handle_scope(env_t, scope_t);
extern int napi_is_exception_pending(env_t, bool *);
extern int napi_get_and_clear_last_exception(env_t, value_t *);
extern int napi_throw(env_t, value_t);
extern int napi_get_last_error_info(env_t, const error_info_t **);
extern int napi_create_buffer_copy(env_t, size_t, const void *, void **, value_t *);
extern int napi_create_arraybuffer(env_t, size_t, void **, value_t *);
extern int napi_create_dataview(env_t, size_t, value_t, size_t, value_t *);
extern int napi_create_typedarray(env_t, int, size_t, value_t, size_t, value_t *);
extern int napi_get_typedarray_info(env_t, value_t, int *, size_t *, void **, value_t *, size_t *);
extern int napi_define_class(env_t, const char *, size_t, callback_t, void *, size_t, const property_t *, value_t *);
extern int napi_wrap(env_t, value_t, void *, finalize_t, void *, ref_t *);
extern int napi_unwrap(env_t, value_t, void **);
extern int napi_remove_wrap(env_t, value_t, void **);
extern int napi_create_reference(env_t, value_t, uint32_t, ref_t *);
extern int napi_reference_unref(env_t, ref_t, uint32_t *);
extern int napi_reference_ref(env_t, ref_t, uint32_t *);
extern int napi_get_reference_value(env_t, ref_t, value_t *);
extern int napi_delete_reference(env_t, ref_t);
extern int napi_create_promise(env_t, deferred_t *, value_t *);
extern int napi_resolve_deferred(env_t, deferred_t, value_t);
extern int napi_get_version(env_t, uint32_t *);
extern int napi_get_node_version(env_t, const version_t **);

static int wrapped = 17;

static value_t invoke(env_t env, info_t info) {
    size_t count = 2;
    value_t argv[2], receiver, result, escaped;
    void *data = NULL;
    int type;
    assert(napi_get_cb_info(env, info, &count, argv, &receiver, &data) == 0);
    assert(data == &wrapped);
    assert(napi_typeof(env, argv[1], &type) == 0 && type == 0);
    if (count == 0) return NULL;
    assert(count == 1);
    scope_t scope;
    assert(napi_open_escapable_handle_scope(env, &scope) == 0);
    int status = napi_call_function(env, receiver, argv[0], 0, NULL, &result);
    if (status == 10) {
        bool pending;
        assert(napi_is_exception_pending(env, &pending) == 0 && pending);
        assert(napi_get_and_clear_last_exception(env, &result) == 0);
        assert(napi_is_exception_pending(env, &pending) == 0 && !pending);
        assert(napi_close_escapable_handle_scope(env, scope) == 0);
        return NULL;
    }
    assert(status == 0);
    assert(napi_escape_handle(env, scope, result, &escaped) == 0);
    assert(napi_escape_handle(env, scope, result, &result) == 12);
    assert(napi_close_escapable_handle_scope(env, scope) == 0);
    return escaped;
}

static value_t constructor(env_t env, info_t info) {
    value_t receiver, target;
    assert(napi_get_cb_info(env, info, NULL, NULL, &receiver, NULL) == 0);
    assert(napi_get_new_target(env, info, &target) == 0 && target != NULL);
    assert(napi_wrap(env, receiver, &wrapped, NULL, NULL, NULL) == 0);
    return NULL;
}

static value_t read_wrapped(env_t env, info_t info) {
    value_t receiver, result;
    ref_t ref;
    uint32_t count;
    void *ptr;
    assert(napi_get_cb_info(env, info, NULL, NULL, &receiver, NULL) == 0);
    assert(napi_create_reference(env, receiver, 1, &ref) == 0);
    assert(napi_reference_unref(env, ref, &count) == 0 && count == 0);
    assert(napi_reference_ref(env, ref, &count) == 0 && count == 1);
    assert(napi_get_reference_value(env, ref, &receiver) == 0);
    assert(napi_delete_reference(env, ref) == 0);
    assert(napi_unwrap(env, receiver, &ptr) == 0 && ptr == &wrapped);
    assert(napi_remove_wrap(env, receiver, &ptr) == 0 && ptr == &wrapped);
    assert(napi_unwrap(env, receiver, &ptr) == 1);
    assert(napi_create_int32(env, wrapped, &result) == 0);
    return result;
}

static value_t raise(env_t env, info_t info) {
    size_t count = 1;
    value_t value;
    assert(napi_get_cb_info(env, info, &count, &value, NULL, NULL) == 0 && count == 1);
    assert(napi_throw(env, value) == 0);
    return NULL;
}

value_t napi_register_module_v1(env_t env, value_t exports) {
    const error_info_t *error;
    uint32_t api;
    const version_t *version;
    value_t value, arg, buffer, view, promise;
    deferred_t deferred;
    void *data;
    int kind;
    size_t length, offset;
    const property_t members[] = {{.utf8name = "read", .method = read_wrapped, .attributes = 5}};
    assert(napi_get_version(env, &api) == 0 && api >= 8);
    assert(napi_get_node_version(env, &version) == 0 && version->release[0] == 'n');
    assert(napi_create_int32(env, version->major, &value) == 0);
    assert(napi_set_named_property(env, exports, "major", value) == 0);
    assert(napi_create_arraybuffer(env, 0, NULL, &arg) == 0);
    assert(napi_get_value_int32(env, arg, &kind) == 6);
    assert(napi_get_last_error_info(env, &error) == 0 && error->status == 6 && error->message);
    assert(napi_set_named_property(env, exports, "empty", arg) == 0);
    assert(napi_create_function(env, "invoke", 6, invoke, &wrapped, &value) == 0);
    assert(napi_set_named_property(env, exports, "invoke", value) == 0);
    assert(napi_create_function(env, "raise", 5, raise, NULL, &value) == 0);
    assert(napi_set_named_property(env, exports, "raise", value) == 0);
    assert(napi_define_class(env, "Native", 6, constructor, NULL, 1, members, &value) == 0);
    assert(napi_set_named_property(env, exports, "Native", value) == 0);
    assert(napi_create_buffer_copy(env, 3, "abc", NULL, &value) == 0);
    assert(napi_set_named_property(env, exports, "buffer", value) == 0);
    assert(napi_create_arraybuffer(env, 8, &data, &buffer) == 0);
    assert(napi_create_typedarray(env, 4, 2, buffer, 2, &value) == 0);
    void *elements;
    assert(napi_get_typedarray_info(env, value, &kind, &length, &elements, NULL, &offset) == 0);
    assert(kind == 4 && length == 2 && offset == 2 && elements == (char *)data + 2);
    assert(napi_create_dataview(env, 4, buffer, 2, &view) == 0);
    assert(napi_set_named_property(env, exports, "array", value) == 0);
    assert(napi_set_named_property(env, exports, "view", view) == 0);
    assert(napi_create_promise(env, &deferred, &promise) == 0);
    assert(napi_create_int32(env, 42, &value) == 0);
    assert(napi_resolve_deferred(env, deferred, value) == 0);
    assert(napi_set_named_property(env, exports, "promise", promise) == 0);
    return NULL;
}
