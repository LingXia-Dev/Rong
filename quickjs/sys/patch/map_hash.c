/* Rong: the hash of a Map or Set string key. build.rs puts this in front of
   map_hash_key() in quickjs.c.

   A string key hashes as it does in the atom table: hash_string(p,
   JS_ATOM_TYPE_STRING) & JS_ATOM_HASH_MASK. Literals and property names are
   atoms and carry that hash already. Another string keeps it in its header,
   which atoms alone used, the first time it is a key, so it is not hashed
   again; JS_ConcatString2() clears it when it appends in place.

   The polynomial h * 263 + c of hash_string8() and hash_string16() is
   computed eight characters a step: the same value, but the characters no
   longer wait on each other's multiply.

   A rope gets the hash of the string it stands for: equal keys must land in
   the same bucket however they were built. hash_string_rope() mixes in the
   length of every piece, so a rope missed the flat string with the same
   text once a table had more than one bucket. */

#define RONG_MH_P1 263u
#define RONG_MH_P2 ((uint32_t)(RONG_MH_P1 * RONG_MH_P1))
#define RONG_MH_P3 ((uint32_t)(RONG_MH_P2 * RONG_MH_P1))
#define RONG_MH_P4 ((uint32_t)(RONG_MH_P3 * RONG_MH_P1))
#define RONG_MH_P5 ((uint32_t)(RONG_MH_P4 * RONG_MH_P1))
#define RONG_MH_P6 ((uint32_t)(RONG_MH_P5 * RONG_MH_P1))
#define RONG_MH_P7 ((uint32_t)(RONG_MH_P6 * RONG_MH_P1))
#define RONG_MH_P8 ((uint32_t)(RONG_MH_P7 * RONG_MH_P1))

#define RONG_MH_STEP8(s, h)                                                  \
    ((h) * RONG_MH_P8 + (uint32_t)(s)[0] * RONG_MH_P7 +                      \
     (uint32_t)(s)[1] * RONG_MH_P6 + (uint32_t)(s)[2] * RONG_MH_P5 +         \
     (uint32_t)(s)[3] * RONG_MH_P4 + (uint32_t)(s)[4] * RONG_MH_P3 +         \
     (uint32_t)(s)[5] * RONG_MH_P2 + (uint32_t)(s)[6] * RONG_MH_P1 +         \
     (uint32_t)(s)[7])

static uint32_t rong_map_hash8(const uint8_t *s, size_t len, uint32_t h)
{
    for (; len >= 8; s += 8, len -= 8)
        h = RONG_MH_STEP8(s, h);
    for (; len > 0; s++, len--)
        h = h * RONG_MH_P1 + *s;
    return h;
}

static uint32_t rong_map_hash16(const uint16_t *s, size_t len, uint32_t h)
{
    for (; len >= 8; s += 8, len -= 8)
        h = RONG_MH_STEP8(s, h);
    for (; len > 0; s++, len--)
        h = h * RONG_MH_P1 + *s;
    return h;
}

/* The polynomial over the characters of a string or rope, continuing from h.
   Ropes are rebalanced past JS_STRING_ROPE_MAX_DEPTH, so the recursion is
   shallow. */
static uint32_t rong_map_hash_chars(JSValueConst val, uint32_t h)
{
    if (JS_VALUE_GET_TAG(val) == JS_TAG_STRING) {
        JSString *p = JS_VALUE_GET_STRING(val);
        if (p->is_wide_char)
            return rong_map_hash16(str16(p), p->len, h);
        return rong_map_hash8(str8(p), p->len, h);
    } else {
        JSStringRope *r = JS_VALUE_GET_STRING_ROPE(val);
        h = rong_map_hash_chars(r->left, h);
        return rong_map_hash_chars(r->right, h);
    }
}

static uint32_t rong_map_hash_flat(JSString *p)
{
    uint32_t h;
    if (p->is_wide_char)
        h = rong_map_hash16(str16(p), p->len, JS_ATOM_TYPE_STRING);
    else
        h = rong_map_hash8(str8(p), p->len, JS_ATOM_TYPE_STRING);
    return (h ^ hash32(p->len)) & JS_ATOM_HASH_MASK;
}

/* hash_string(p, JS_ATOM_TYPE_STRING) & JS_ATOM_HASH_MASK of the text of a
   string or rope. A zero hash is not remembered and is computed each time. */
static uint32_t rong_map_hash_string(JSValueConst val)
{
    if (JS_VALUE_GET_TAG(val) == JS_TAG_STRING) {
        JSString *p = JS_VALUE_GET_STRING(val);
        uint32_t h;
        if (p->atom_type == JS_ATOM_TYPE_STRING)
            return p->hash;
        if (p->atom_type == 0 && p->hash != 0)
            return p->hash;
        h = rong_map_hash_flat(p);
        /* other atoms (symbol descriptions) have no room for it */
        if (p->atom_type == 0)
            p->hash = h;
        return h;
    } else {
        JSStringRope *r = JS_VALUE_GET_STRING_ROPE(val);
        uint32_t h = rong_map_hash_chars(val, JS_ATOM_TYPE_STRING);
        return (h ^ hash32(r->len)) & JS_ATOM_HASH_MASK;
    }
}

/* The bucket is the low bits of the hash, but a number's hash only varied in
   its high bits (the low word of a small integer's double is zero) and an
   object's lacked the low bits of its aligned address: a Map of 10,000
   integers kept dozens of keys per bucket. Mix every bit into the low ones
   (the finalizer of MurmurHash3). Strings are left alone: their polynomial
   ends with the last characters in the low bits, and mixing made lookups of
   short keys slower. */
static inline uint32_t rong_map_hash_mix(uint32_t h)
{
    h ^= h >> 16;
    h *= 0x85ebca6bu;
    h ^= h >> 13;
    h *= 0xc2b2ae35u;
    h ^= h >> 16;
    return h;
}

#undef RONG_MH_STEP8
