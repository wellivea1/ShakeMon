/* Non-production differential oracle. */

#include "libmseed.h"

#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define ORACLE_SCHEMA "eew-libmseed-oracle-observation-v1"
#define EXPECTED_LIBMSEED_VERSION "3.5.4"
#define MAX_RECORD_BYTES (1024U * 1024U)

static int open_binary(FILE **stream, const char *path)
{
#if defined(_MSC_VER)
  return fopen_s(stream, path, "rb");
#else
  *stream = fopen(path, "rb");
  return (*stream == NULL) ? 1 : 0;
#endif
}

static int read_record(const char *path, char **buffer, uint64_t *length)
{
  FILE *stream = NULL;
  long file_length;
  size_t bytes_read;

  *buffer = NULL;
  *length = 0;
  if (open_binary(&stream, path) != 0 || stream == NULL)
  {
    fprintf(stderr, "oracle: cannot open input\n");
    return 1;
  }
  if (fseek(stream, 0, SEEK_END) != 0)
  {
    fprintf(stderr, "oracle: cannot seek input\n");
    fclose(stream);
    return 1;
  }
  file_length = ftell(stream);
  if (file_length < 0 || (unsigned long)file_length > (unsigned long)MAX_RECORD_BYTES)
  {
    fprintf(stderr, "oracle: input length is invalid or above one MiB\n");
    fclose(stream);
    return 1;
  }
  if (fseek(stream, 0, SEEK_SET) != 0)
  {
    fprintf(stderr, "oracle: cannot rewind input\n");
    fclose(stream);
    return 1;
  }
  *buffer = (char *)malloc((file_length == 0) ? 1U : (size_t)file_length);
  if (*buffer == NULL)
  {
    fprintf(stderr, "oracle: allocation failed\n");
    fclose(stream);
    return 1;
  }
  bytes_read = fread(*buffer, 1, (size_t)file_length, stream);
  if (bytes_read != (size_t)file_length || fclose(stream) != 0)
  {
    fprintf(stderr, "oracle: input read failed\n");
    free(*buffer);
    *buffer = NULL;
    return 1;
  }
  *length = (uint64_t)file_length;
  return 0;
}

static void write_json_string_n(const char *text, size_t length)
{
  size_t index;
  putchar(34);
  for (index = 0; index < length; ++index)
  {
    const unsigned char byte = (unsigned char)text[index];
    switch (byte)
    {
    case 34:
      putchar(92);
      putchar(34);
      break;
    case 92:
      putchar(92);
      putchar(92);
      break;
    case 8:
      putchar(92);
      putchar('b');
      break;
    case 12:
      putchar(92);
      putchar('f');
      break;
    case 10:
      putchar(92);
      putchar('n');
      break;
    case 13:
      putchar(92);
      putchar('r');
      break;
    case 9:
      putchar(92);
      putchar('t');
      break;
    default:
      if (byte < 0x20U)
      {
        putchar(92);
        printf("u%04x", (unsigned int)byte);
      }
      else
      {
        putchar((int)byte);
      }
      break;
    }
  }
  putchar(34);
}

static void write_json_string(const char *text)
{
  write_json_string_n(text, strlen(text));
}

static void write_key(const char *name)
{
  write_json_string(name);
  putchar(':');
}

static uint32_t float_bits(float value)
{
  uint32_t bits;
  memcpy(&bits, &value, sizeof(bits));
  return bits;
}

static uint64_t double_bits(double value)
{
  uint64_t bits;
  memcpy(&bits, &value, sizeof(bits));
  return bits;
}

static int write_sample_values(const MS3Record *record)
{
  int64_t index;
  if (record->numsamples < 0 || (record->numsamples > 0 && record->datasamples == NULL))
  {
    fprintf(stderr, "oracle: invalid unpacked sample buffer\n");
    return 1;
  }
  putchar('[');
  for (index = 0; index < record->numsamples; ++index)
  {
    if (index != 0)
    {
      putchar(',');
    }
    if (record->sampletype == 'i')
    {
      const int32_t *samples = (const int32_t *)record->datasamples;
      printf("%" PRId32, samples[index]);
    }
    else if (record->sampletype == 'f')
    {
      const float *samples = (const float *)record->datasamples;
      putchar(34);
      printf("%08" PRIx32, float_bits(samples[index]));
      putchar(34);
    }
    else if (record->sampletype == 'd')
    {
      const double *samples = (const double *)record->datasamples;
      putchar(34);
      printf("%016" PRIx64, double_bits(samples[index]));
      putchar(34);
    }
    else
    {
      fprintf(stderr, "oracle: unsupported unpacked sample type\n");
      return 1;
    }
  }
  putchar(']');
  return 0;
}

static void write_identity(void)
{
  write_key("schema");
  write_json_string(ORACLE_SCHEMA);
  putchar(',');
  write_key("libmseed_version");
  write_json_string(LIBMSEED_VERSION);
  putchar(',');
}

static void write_rejection(uint64_t input_length, int error_code)
{
  putchar('{');
  write_identity();
  write_key("status");
  write_json_string("reject");
  putchar(',');
  write_key("input_length");
  printf("%" PRIu64, input_length);
  putchar(',');
  write_key("error_code");
  printf("%d", error_code);
  putchar(',');
  write_key("error");
  write_json_string(ms_errorstr(error_code));
  putchar('}');
  putchar(10);
}

static void next_key(const char *name)
{
  putchar(',');
  write_key(name);
}

static int write_acceptance(uint64_t input_length, const MS3Record *record)
{
  const nstime_t end_time = msr3_endtime(record);
  const nstime_t sample_period = msr3_nsperiod(record);
  const double effective_rate = msr3_sampratehz(record);
  const char sample_type[2] = {record->sampletype, 0};

  putchar('{');
  write_identity();
  write_key("status");
  write_json_string("accept");
  next_key("input_length");
  printf("%" PRIu64, input_length);
  next_key("record_length");
  printf("%" PRId32, record->reclen);
  next_key("sid");
  write_json_string(record->sid);
  next_key("format_version");
  printf("%u", (unsigned int)record->formatversion);
  next_key("flags");
  printf("%u", (unsigned int)record->flags);
  next_key("start_time_unix_nanos");
  printf("%" PRId64, (int64_t)record->starttime);
  next_key("wire_sample_rate_bits");
  putchar(34);
  printf("%016" PRIx64, double_bits(record->samprate));
  putchar(34);
  next_key("effective_sample_rate_bits");
  putchar(34);
  printf("%016" PRIx64, double_bits(effective_rate));
  putchar(34);
  next_key("encoding");
  printf("%d", (int)record->encoding);
  next_key("publication_version");
  printf("%u", (unsigned int)record->pubversion);
  next_key("sample_count");
  printf("%" PRId64, (int64_t)record->samplecnt);
  next_key("crc");
  printf("%" PRIu32, record->crc);
  next_key("extra_headers");
  if (record->extra != NULL && record->extralength > 0)
  {
    write_json_string_n(record->extra, (size_t)record->extralength);
  }
  else
  {
    fputs("null", stdout);
  }
  next_key("data_length");
  printf("%" PRIu32, record->datalength);
  next_key("unpacked_samples");
  printf("%" PRId64, (int64_t)record->numsamples);
  next_key("sample_type");
  write_json_string(sample_type);
  next_key("sample_values");
  if (write_sample_values(record) != 0)
  {
    return 1;
  }
  next_key("end_time_unix_nanos");
  printf("%" PRId64, (int64_t)end_time);
  next_key("sample_period_nanos");
  printf("%" PRId64, (int64_t)sample_period);
  putchar('}');
  putchar(10);
  return 0;
}

int main(int argc, char **argv)
{
  char *record_bytes = NULL;
  uint64_t record_length = 0;
  MS3Record *record = NULL;
  int parse_result;
  int output_result;

  if (argc != 2)
  {
    fprintf(stderr, "usage: libmseed-oracle RECORD\n");
    return 2;
  }
  if (strcmp(LIBMSEED_VERSION, EXPECTED_LIBMSEED_VERSION) != 0)
  {
    fprintf(stderr, "oracle: compile-time libmseed version mismatch\n");
    return 2;
  }
  if (read_record(argv[1], &record_bytes, &record_length) != 0)
  {
    return 2;
  }

  parse_result = msr3_parse(record_bytes, record_length, &record,
                            MSF_UNPACKDATA | MSF_VALIDATECRC, 0);
  if (parse_result != MS_NOERROR)
  {
    write_rejection(record_length, parse_result);
    msr3_free(&record);
    free(record_bytes);
    return 0;
  }
  if (record == NULL)
  {
    fprintf(stderr, "oracle: parser succeeded without a record\n");
    free(record_bytes);
    return 2;
  }

  output_result = write_acceptance(record_length, record);
  msr3_free(&record);
  free(record_bytes);
  return (output_result == 0) ? 0 : 2;
}
