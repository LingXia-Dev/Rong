/* Rong: the hash of a Map or Set string key. build.rs puts this in front of
   map_hash_key() in quickjs.c.

   It is the polynomial h * 263 + c of hash_string8() and hash_string16(),
   computed eight characters a step. The value is the same, but the
   characters no longer wait on each other's multiply, so a long key hashes
   several times faster.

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

/* Equal to hash_string(p, 0) for a flat string. */
static uint32_t rong_map_hash_string(JSValueConst val)
{
    uint32_t len;
    if (JS_VALUE_GET_TAG(val) == JS_TAG_STRING)
        len = JS_VALUE_GET_STRING(val)->len;
    else
        len = JS_VALUE_GET_STRING_ROPE(val)->len;
    return rong_map_hash_chars(val, 0) ^ hash32(len);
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
