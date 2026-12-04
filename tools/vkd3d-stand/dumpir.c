#include "dxil_spirv_c.h"
#include <stdio.h>
#include <stdlib.h>
int main(int argc, char **argv)
{
    FILE *f = fopen(argv[1], "rb");
    fseek(f, 0, SEEK_END); long n = ftell(f); fseek(f, 0, SEEK_SET);
    void *d = malloc(n); fread(d, 1, n, f); fclose(f);
    dxil_spv_parsed_blob blob = NULL;
    if (dxil_spv_parse_dxil_blob(d, n, &blob) != DXIL_SPV_SUCCESS) { fprintf(stderr, "parse fail\n"); return 1; }
    dxil_spv_parsed_blob_dump_llvm_ir(blob);
    dxil_spv_parsed_blob_free(blob);
    free(d);
    return 0;
}
