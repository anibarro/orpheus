#include "ats2851_loader_bond_nor.h"

static int power_of_two(uint32_t bytes)
{
    return bytes && !(bytes & (bytes - 1));
}

static int fits_flash(const struct ats2851_loader_nor_range *range, uint32_t capacity)
{
    return range->bytes && range->offset < capacity && range->bytes <= capacity - range->offset;
}

static int32_t read_bank(void *context, uint32_t bank, uint8_t *body, uint32_t body_bytes,
                         uint8_t *marker, uint32_t marker_bytes)
{
    const struct ats2851_loader_bond_nor *nor = context;
    if (bank >= 2 || !body || !marker || body_bytes != nor->body_bytes || marker_bytes != nor->marker_bytes)
        return -1;

    uint32_t offset = nor->bank[bank];
    int32_t status = nor->io->read(nor->io->context, offset, body, body_bytes);
    if (status) return status;
    return nor->io->read(nor->io->context, offset + nor->marker_offset, marker, marker_bytes);
}

static int32_t erase_bank(void *context, uint32_t bank)
{
    const struct ats2851_loader_bond_nor *nor = context;
    if (bank >= 2) return -1;
    return nor->io->erase(nor->io->context, nor->bank[bank], nor->erase_bytes, nor->erase_opcode);
}

static int32_t program_bank(void *context, uint32_t bank, uint32_t part, const uint8_t *data, uint32_t bytes)
{
    const struct ats2851_loader_bond_nor *nor = context;
    if (bank >= 2 || !data || part > ATS2851_BOND_MARKER) return -1;
    uint32_t offset = nor->bank[bank];
    if (part == ATS2851_BOND_MARKER) {
        if (bytes != nor->marker_bytes) return -1;
        return nor->io->program_page(nor->io->context, offset + nor->marker_offset, data, bytes);
    }
    if (bytes != nor->body_bytes) return -1;

    /* The body starts on a page boundary, as does each full chunk. */
    while (bytes) {
        uint32_t chunk = bytes < nor->page_bytes ? bytes : nor->page_bytes;
        int32_t status = nor->io->program_page(nor->io->context, offset, data, chunk);
        if (status) return status;
        offset += chunk;
        data += chunk;
        bytes -= chunk;
    }
    return 0;
}

int32_t ats2851_loader_bond_nor_init(const struct ats2851_loader_bond_nor_config *config,
                                     const struct ats2851_bonds_v2 *bonds,
                                     struct ats2851_loader_bond_nor *out)
{
    if (!config || !config->geometry || !config->io || !config->io->read || !out ||
        !bonds || bonds->version != ATS2851_BONDS_API_VERSION || (config->reservation_count && !config->reserved) ||
        config->erase_index >= 4 || config->bank[0] == config->bank[1]) return -1;

    const struct ats2851_nor_info *geometry = config->geometry;
    const struct ats2851_loader_nor_io *io = config->io;
    const struct ats2851_nor_erase_type *erase = &geometry->erase[config->erase_index];
    uint32_t page = geometry->page_bytes;
    if ((io->erase != 0) != (io->program_page != 0) ||
        !fits_flash(&config->allowed, geometry->capacity_bytes) || !power_of_two(page) ||
        !power_of_two(erase->bytes) || !erase->opcode || erase->opcode >= 0xff ||
        page > erase->bytes || !bonds->body_bytes || bonds->body_bytes > erase->bytes - page ||
        !bonds->marker_bytes || bonds->marker_bytes > page)
        return -1;

    uint32_t allowed_end = config->allowed.offset + config->allowed.bytes;
    for (unsigned bank = 0; bank < 2; ++bank) {
        uint32_t offset = config->bank[bank];
        if ((offset & (erase->bytes - 1)) || offset < config->allowed.offset ||
            offset > allowed_end || erase->bytes > allowed_end - offset) return -1;

        uint32_t end = offset + erase->bytes;
        for (uint32_t i = 0; i < config->reservation_count; ++i) {
            const struct ats2851_loader_nor_range *reserved = &config->reserved[i];
            if (!fits_flash(reserved, geometry->capacity_bytes) ||
                (offset < reserved->offset + reserved->bytes && reserved->offset < end)) return -1;
        }
    }

    *out = (struct ats2851_loader_bond_nor) {
        .flash = {out, read_bank, io->erase ? erase_bank : 0, io->program_page ? program_bank : 0},
        .io = io, .bank = {config->bank[0], config->bank[1]},
        .erase_bytes = erase->bytes, .erase_opcode = erase->opcode, .page_bytes = page,
        .body_bytes = bonds->body_bytes, .marker_bytes = bonds->marker_bytes,
        .marker_offset = (bonds->body_bytes + page - 1) & ~(page - 1),
    };
    return 0;
}

static int32_t guard_result(int32_t status)
{
    return status < 0 ? ATS2851_LOADER_BOND_SAVE_GUARD_ERROR : ATS2851_LOADER_BOND_SAVE_PENDING;
}

int32_t ats2851_loader_bond_save_step(const struct ats2851_bonds_v2 *bonds, void *module,
                                      const struct ats2851_bond_flash *flash,
                                      const struct ats2851_loader_bond_guard *guard,
                                      struct ats2851_loader_bond_save *save)
{
    if (!save || !bonds || !module || !flash || !guard)
        return ATS2851_LOADER_BOND_SAVE_INVALID;

    if (save->phase == ATS2851_LOADER_BOND_SAVE_BEGIN) {
        if (bonds->version != ATS2851_BONDS_API_VERSION || bonds->can_persist != 1 || !bonds->save ||
            !flash->read || !flash->erase || !flash->program || !guard->acquire || !guard->ready || !guard->release)
            return ATS2851_LOADER_BOND_SAVE_INVALID;
        save->guard_status = guard->acquire(guard->context);
        if (save->guard_status) return guard_result(save->guard_status);
        save->bonds = bonds;
        save->module = module;
        save->flash = flash;
        save->guard = guard;
        save->journal_status = bonds->save(module, flash);
        save->phase = ATS2851_LOADER_BOND_SAVE_WAIT_READY;
    } else if (bonds != save->bonds || module != save->module || flash != save->flash || guard != save->guard) {
        return ATS2851_LOADER_BOND_SAVE_INVALID;
    }

    if (save->phase == ATS2851_LOADER_BOND_SAVE_WAIT_READY) {
        save->guard_status = guard->ready(guard->context);
        if (save->guard_status) return guard_result(save->guard_status);
        save->phase = ATS2851_LOADER_BOND_SAVE_RELEASE;
    }

    if (save->phase == ATS2851_LOADER_BOND_SAVE_RELEASE) {
        save->guard_status = guard->release(guard->context);
        if (save->guard_status) return guard_result(save->guard_status);
        save->phase = ATS2851_LOADER_BOND_SAVE_COMPLETE;
    }

    return save->phase == ATS2851_LOADER_BOND_SAVE_COMPLETE ? ATS2851_LOADER_BOND_SAVE_DONE
                                                           : ATS2851_LOADER_BOND_SAVE_INVALID;
}
