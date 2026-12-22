#!/usr/bin/env bash
set -euo pipefail

# Reproducible Azure Windows VM lifecycle manager for winet4.
# Reuses the existing resource group win-wdk-test-24063 / VM wdk-test by default.

RG="${WINET4_AZ_RG:-win-wdk-test-24063}"
VM="${WINET4_AZ_VM:-wdk-test}"
SNAPSHOT="${WINET4_AZ_SNAPSHOT:-wdk-clean}"
ZONE="${WINET4_AZ_ZONE:-1}"

cmd="${1:-help}"
shift || true

case "$cmd" in
  status)
    az vm list -g "$RG" -d -o table
    az snapshot list -g "$RG" -o table
    ;;
  start)
    az vm start -g "$RG" -n "$VM" -o none
    echo "VM $VM started."
    ;;
  stop|deallocate)
    az vm deallocate -g "$RG" -n "$VM" -o none
    echo "VM $VM deallocated (compute cost = \$0/hr)."
    ;;
  run)
    script_path="${1:?Usage: $0 run <script.ps1> [param=val ...]}"
    shift
    if [ "$#" -gt 0 ]; then
      az vm run-command invoke -g "$RG" -n "$VM" \
        --command-id RunPowerShellScript \
        --scripts "@${script_path}" \
        --parameters "$@" \
        --query 'value[].message' -o tsv
    else
      az vm run-command invoke -g "$RG" -n "$VM" \
        --command-id RunPowerShellScript \
        --scripts "@${script_path}" \
        --query 'value[].message' -o tsv
    fi
    ;;
  snapshot)
    snap_name="${1:-winet4-ready}"
    az vm deallocate -g "$RG" -n "$VM" -o none
    disk_id=$(az vm show -g "$RG" -n "$VM" --query storageProfile.osDisk.managedDisk.id -o tsv)
    az snapshot create -g "$RG" -n "$snap_name" --source "$disk_id" \
      --incremental true --sku Standard_LRS --query provisioningState -o tsv
    echo "Incremental snapshot '$snap_name' created."
    ;;
  recover)
    snap_name="${1:-$SNAPSHOT}"
    az vm deallocate -g "$RG" -n "$VM" -o none
    old_disk=$(az vm show -g "$RG" -n "$VM" --query storageProfile.osDisk.managedDisk.id -o tsv)
    snap_id=$(az snapshot show -g "$RG" -n "$snap_name" --query id -o tsv)
    new_disk=$(az disk create -g "$RG" -n "wdk-restore-$(date +%s)" --source "$snap_id" \
      --zone "$ZONE" --sku StandardSSD_LRS --query id -o tsv)
    az vm update -g "$RG" -n "$VM" --os-disk "$new_disk" -o none
    # Immediately remove the old OS disk so orphaned disks do not accrue storage fees.
    az disk delete --ids "$old_disk" --yes -o none || true
    az vm start -g "$RG" -n "$VM" -o none
    echo "VM $VM recovered from snapshot '$snap_name' and old disk deleted."
    ;;
  keep-vm)
    if systemctl is-enabled wdk24063.timer >/dev/null 2>&1; then
      systemctl disable --now wdk24063.timer
      echo "Disabled auto-delete timer wdk24063.timer. Remember to run '$0 cleanup' when done."
    else
      echo "wdk24063.timer is already disabled."
    fi
    ;;
  cleanup)
    echo "Deleting entire resource group $RG (stops all storage/IP/snapshot charges)..."
    az group delete -n "$RG" --yes --no-wait
    echo "Deletion initiated for $RG."
    ;;
  *)
    cat <<USAGE
Usage: $0 <command> [args]
  status                 Show VM power state and snapshots
  start                  Start VM
  stop | deallocate      Deallocate VM (stops compute billing)
  run <file.ps1> [args]  Execute PowerShell script on VM via Azure Run Command
  snapshot [name]        Deallocate VM and take an incremental recovery snapshot
  recover [snap_name]    Restore OS disk from snapshot and delete broken disk
  keep-vm                Disable the temporary 6:08 PM auto-delete timer
  cleanup                Delete entire Azure resource group ($RG)
USAGE
    exit 2
    ;;
esac
